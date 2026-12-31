import { MarkButton } from './components/Fold';
import { unfoldFor, useFold } from './lib/folds';
import { startTransition, useEffect, useState } from 'react';
import { reportNotice, useStoreFailure, useStoreNotice } from './lib/storeStatus';
import type { ExampleTarget } from './lib/examples';
import { runExample } from './hooks/useExample';
import { PanelBoundary } from './components/ui';
import GrpcPanel from './panels/grpc/GrpcPanel';
import HttpPanel from './panels/http/HttpPanel';
import RedisPanel from './panels/redis/RedisPanel';
import DbPanel from './panels/db/DbPanel';
import KafkaPanel from './panels/kafka/KafkaPanel';
import PulsarPanel from './panels/pulsar/PulsarPanel';
import WsPanel from './panels/ws/WsPanel';
import WebhookPanel from './panels/webhook/WebhookPanel';
import DiagPanel from './panels/diag/DiagPanel';
import UtilsPanel from './panels/utils/UtilsPanel';
import AiPanel from './ai/panel/AiPanel';
import CommandsPanel from './panels/commands/CommandsPanel';
import LogsPanel from './panels/logs/LogsPanel';
import ConfigPanel from './panels/config/ConfigPanel';
import MetricsPanel from './panels/metrics/MetricsPanel';
import { Here, Icon, toneOf } from './components/Icon';
import SettingsPanel from './panels/settings/SettingsPanel';
import { AI_ARRIVED, startAi, useAiWaiting, type AiArrived } from './ai/assistant';
import { AiArrivals } from './ai/AiArrivals';
import { call } from './ai/panel/api';
import { useLoad } from './ai/panel/ui';
import { Switcher } from './components/Switcher';
import { setNavigator } from './lib/nav';
import { openDialog, windowShortcut } from './lib/shortcuts';
import FlowPanel from './panels/flow/FlowPanel';
import LoadPanel from './panels/load/LoadPanel';
import SafetyPanel from './panels/safety/SafetyPanel';
import DeployPanel from './panels/deploy/DeployPanel';
import { AiFlagKeeper, AiFlagList } from './ai/AiFlags';

type Tab = 'http' | 'flow' | 'grpc' | 'db' | 'redis' | 'ws' | 'pulsar' | 'kafka' | 'webhook' | 'diag' | 'utils' | 'commands' | 'logs' | 'config' | 'metrics' | 'deploy' | 'load' | 'safety' | 'ai';

const LS_TAB = 'conduit.tab.v1';
const LS_THEME = 'conduit.theme.v1';
const LS_WELCOMED = 'conduit.welcomed.v1';

type Theme = 'auto' | 'light' | 'dark';

const THEMES: { id: Theme; label: string; title: string }[] = [
  { id: 'auto', label: 'Auto', title: 'Follow the system appearance' },
  { id: 'light', label: 'Light', title: 'Always light' },
  { id: 'dark', label: 'Dark', title: 'Always dark' },
];

function applyTheme(t: Theme): void {
  const root = document.documentElement;
  if (t === 'auto') root.removeAttribute('data-theme');
  else root.setAttribute('data-theme', t);
}

/** The panels in groups, in order: what Conduit talks to first, then what it watches and runs,
 *  then the tools. Down the side of a wide window each group has its name; in a narrow one the
 *  panels are a row, and a thin line marks where a group starts. */
const TABS: { id: Tab; label: string; group: string; Panel: () => JSX.Element }[] = [
  { id: 'http', label: 'HTTP', group: 'Requests', Panel: HttpPanel },
  { id: 'grpc', label: 'gRPC', group: 'Requests', Panel: GrpcPanel },
  { id: 'ws', label: 'WS/SSE', group: 'Requests', Panel: WsPanel },
  { id: 'webhook', label: 'Webhook', group: 'Requests', Panel: WebhookPanel },
  { id: 'flow', label: 'Flow', group: 'Requests', Panel: FlowPanel },
  { id: 'db', label: 'DB', group: 'Data', Panel: DbPanel },
  { id: 'redis', label: 'Redis', group: 'Data', Panel: RedisPanel },
  { id: 'kafka', label: 'Kafka', group: 'Data', Panel: KafkaPanel },
  { id: 'pulsar', label: 'Pulsar', group: 'Data', Panel: PulsarPanel },
  { id: 'logs', label: 'Logs', group: 'Observe', Panel: LogsPanel },
  { id: 'metrics', label: 'Metrics', group: 'Observe', Panel: MetricsPanel },
  { id: 'config', label: 'Config', group: 'Observe', Panel: ConfigPanel },
  { id: 'diag', label: 'Diag', group: 'Observe', Panel: DiagPanel },
  { id: 'deploy', label: 'Deploy', group: 'Operate', Panel: DeployPanel },
  { id: 'commands', label: 'Commands', group: 'Operate', Panel: CommandsPanel },
  { id: 'load', label: 'Load', group: 'Operate', Panel: LoadPanel },
  { id: 'safety', label: 'Safety', group: 'Operate', Panel: SafetyPanel },
  { id: 'utils', label: 'Utils', group: 'Tools', Panel: UtilsPanel },
  { id: 'ai', label: 'AI', group: 'Assistant', Panel: AiPanel },
];

/** Kept whole: a new object each time would draw every panel again. */
const HERE = Object.fromEntries(TABS.map((t) => [t.id, { icon: t.id, tone: toneOf(t.group) }]));
const SETTINGS = { icon: 'settings' };

const IS_MAC = navigator.platform.startsWith('Mac');
const MOD = IS_MAC ? '⌘' : 'Ctrl+';

export default function App() {
  const [tab, setTab] = useState<Tab>(() => {
    const t = localStorage.getItem(LS_TAB) as Tab;
    return TABS.some((x) => x.id === t) ? t : 'http';
  });
  const [welcome, setWelcome] = useState(() => !localStorage.getItem(LS_WELCOMED) && !localStorage.getItem(LS_TAB));

  const [theme, setTheme] = useState<Theme>(() => {
    const t = localStorage.getItem(LS_THEME) as Theme;
    return THEMES.some((x) => x.id === t) ? t : 'auto';
  });

  useEffect(() => {
    applyTheme(theme);
    localStorage.setItem(LS_THEME, theme);
  }, [theme]);

  // the open panel first: the others are built once it can be seen, without holding it up
  const [others, setOthers] = useState(false);
  useEffect(() => startTransition(() => setOthers(true)), []);

  const [navFold, setNavFold] = useFold('panels');
  const [settings, setSettings] = useState(false);
  const [switching, setSwitching] = useState(false);
  // what the assistant prepared that waits, counted on each panel's tab
  const waiting = useAiWaiting();
  // and on the AI tab, what waits in the inbox: red when the assistant cannot go on without it
  const inbox = useLoad(() => call<{ inbox: number; blocking: number }>('GET', '/overview/status'), ['inbox']).value;
  const waitingIn = (id: string) => (id === 'ai' ? (inbox?.inbox ?? 0) : waiting.filter((w) => w.target === id).length);

  // something about this start the user should know (data that could not be moved, say)
  useEffect(() => {
    fetch('/api/settings')
      .then((r) => r.json())
      .then((v) => v?.notice && reportNotice(v.notice))
      .catch(() => undefined);
  }, []);

  // what the AI assistant prepares opens in its panel, brought forward
  useEffect(() => {
    // every panel has to be there to take what is sent to it
    if (!others) return;
    const openPanel = (name: string) => {
      const n = name.trim().toLowerCase();
      const t = TABS.find((x) => x.id === n || x.label.toLowerCase() === n);
      if (!t) return null;
      select(t.id);
      // whatever is sent there is seen, also in a half that was folded away
      document.querySelectorAll(`#panel-${t.id} .layout`).forEach(unfoldFor);
      return t.label;
    };
    // a panel opening another (Deploy a pod's log in Logs) goes the same way
    setNavigator(openPanel);
    return startAi(openPanel);
  }, [others]);

  // what the assistant prepared goes in a panel's form: opened if it was folded away, or it would
  // wait unseen by someone who is in that panel already
  useEffect(() => {
    const on = (e: Event) => {
      const form = document.querySelector(`#panel-${(e as CustomEvent<AiArrived>).detail.target} .layout > .left`);
      if (form) unfoldFor(form);
    };
    window.addEventListener(AI_ARRIVED, on);
    return () => window.removeEventListener(AI_ARRIVED, on);
  }, []);

  // the chosen tab scrolled into view when the tab row scrolls
  useEffect(() => {
    document.querySelector('.toptab.active')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }, [tab]);

  const closeWelcome = () => {
    setWelcome(false);
    localStorage.setItem(LS_WELCOMED, '1');
  };

  const select = (t: Tab) => {
    setSettings(false);
    setTab(t);
    localStorage.setItem(LS_TAB, t);
    closeWelcome();
  };

  const start = (t: Tab, example: ExampleTarget) => {
    select(t);
    document.querySelectorAll(`#panel-${t} .layout`).forEach(unfoldFor);
    runExample(example);
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const what = windowShortcut(e, { mac: IS_MAC, dialog: openDialog() });
      if (what === null) return;
      e.preventDefault();
      if (what === 'goto') setSwitching((s) => !s);
      else select(TABS[what].id);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  // the tab row is one stop for Tab: the arrows move along it (and open what they reach), Home
  // and End go to its ends
  // the list of panels stands at the side, or lies along the top (as in style.css)
  const [aside, setAside] = useState(() => matchMedia('(min-width: 1100px)').matches);
  useEffect(() => {
    const wide = matchMedia('(min-width: 1100px)');
    const follow = () => setAside(wide.matches);
    wide.addEventListener('change', follow);
    return () => wide.removeEventListener('change', follow);
  }, []);
  const shownTab = welcome || settings ? null : tab;
  const onTabKey = (e: React.KeyboardEvent, i: number) => {
    const to = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? i + 1 : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? i - 1 : e.key === 'Home' ? 0 : e.key === 'End' ? TABS.length - 1 : null;
    if (to === null) {
      if (e.key === 'Enter' || e.key === ' ') select(TABS[i].id);
      return;
    }
    e.preventDefault();
    const next = (to + TABS.length) % TABS.length;
    select(TABS[next].id);
    document.getElementById(`toptab-${TABS[next].id}`)?.focus();
  };

  return (
    <div className="app">
      <header className="topbar">
        <span className="brand">
          <span className="brand-mark" aria-hidden="true">
            C
          </span>
          <span className="brand-text">Conduit</span>
        </span>
        <MarkButton mark="side" className="panels-fold" label={navFold ? 'Show the names of the panels' : 'Show only the icons of the panels'} onClick={() => setNavFold(navFold ? '' : 'icons')} />
        {/* a phone: the panels as one menu rather than rows of tabs */}
        <select
          className="toptabs-select"
          aria-label="Panel"
          value={welcome ? '' : settings ? 'settings' : tab}
          onChange={(e) => (e.target.value === 'settings' ? (closeWelcome(), setSettings(true)) : select(e.target.value as Tab))}
        >
          {welcome && <option value="">Start here</option>}
          {settings && <option value="settings">Settings</option>}
          {[...new Set(TABS.map((t) => t.group))].map((g) => (
            <optgroup key={g} label={g}>
              {TABS.filter((t) => t.group === g).map((t) => (
                <option key={t.id} value={t.id}>
                  {t.label}
                  {waitingIn(t.id) > 0 ? (t.id === 'ai' ? ` (${waitingIn(t.id)} in the inbox)` : ` (${waitingIn(t.id)} from the AI)`) : ''}
                </option>
              ))}
            </optgroup>
          ))}
        </select>
        <div className="top-actions">
          <button type="button" className="btn-ghost btn-sm switcher-open" title={`Go to a panel, an AI page, or what the assistant prepared (${MOD}K)`} onClick={() => setSwitching(true)}>
            Go to… <kbd>{MOD}K</kbd>
          </button>
          <button
            type="button"
            className={`btn-ghost btn-sm ${welcome ? 'btn-on' : ''}`}
            title="What Conduit does and where to start"
            onClick={() => {
              setSettings(false);
              if (welcome) closeWelcome();
              else setWelcome(true);
            }}
          >
            Start here
          </button>
          <button
            type="button"
            className={`btn-ghost btn-sm ${settings ? 'btn-on' : ''}`}
            title="Ports, the data folder, and Reset data"
            onClick={() => {
              closeWelcome();
              setSettings((o) => !o);
            }}
          >
            Settings
          </button>
          <div className="seg seg-sm" role="group" aria-label="Theme">
            {THEMES.map((t) => (
              <button
                key={t.id}
                type="button"
                className={theme === t.id ? 'on' : undefined}
                title={t.title}
                aria-pressed={theme === t.id}
                onClick={() => setTheme(t.id)}
              >
                {t.label}
              </button>
            ))}
          </div>
        </div>
      </header>
      <StoreAlert />
      <AiFlagKeeper />
      <AiArrivals shown={welcome || settings ? null : tab} labelOf={(id) => TABS.find((t) => t.id === id)?.label ?? id} />
      {switching && (
        <Switcher
          panels={TABS}
          onPanel={(id) => select(id as Tab)}
          onSettings={() => {
            closeWelcome();
            setSettings(true);
          }}
          onClose={() => setSwitching(false)}
        />
      )}
      <div className={`app-body ${navFold ? 'nav-folded' : ''}`}>
        <nav className="toptabs" role="tablist" aria-label="Panels" aria-orientation={aside ? 'vertical' : 'horizontal'}>
          {TABS.map((t, i) => [
            TABS[i - 1]?.group !== t.group && (
              // one panel alone needs no name above its own
              <span key={`sep-${t.group}`} className={`toptab-sep ${TABS.filter((x) => x.group === t.group).length === 1 ? 'toptab-sep-bare' : ''}`} aria-hidden title={t.group}>
                {t.group}
              </span>
            ),
            <span
              key={t.id}
              id={`toptab-${t.id}`}
              className={`toptab ${!welcome && !settings && tab === t.id ? 'active' : ''}`}
              role="tab"
              // named by the panel alone; how many things wait there is said beside the name
              aria-label={t.label}
              aria-describedby={waitingIn(t.id) > 0 ? `waiting-${t.id}` : undefined}
              aria-selected={!welcome && !settings && tab === t.id}
              // one tab in the Tab order: the open one, or the first while none is
              tabIndex={(shownTab ?? TABS[0].id) === t.id ? 0 : -1}
              title={i < 10 ? `${t.label} (${MOD}${i === 9 ? 0 : i + 1})` : `${t.label} (${MOD}K, then its name)`}
              onClick={() => select(t.id)}
              onKeyDown={(e) => onTabKey(e, i)}
            >
              <Icon name={t.id} tone={toneOf(t.group)} />
              <span className="nav-name">{t.label}</span>
              {waitingIn(t.id) > 0 && (
                <span
                  className={`toptab-count ${t.id === 'ai' && inbox?.blocking ? 'toptab-count-bad' : ''}`}
                  id={`waiting-${t.id}`}
                  title={t.id === 'ai' ? 'Waiting for you in the inbox' : 'Prepared by the AI assistant, waiting for you'}
                >
                  {waitingIn(t.id)}
                  <span className="sr-only">{t.id === 'ai' ? ' waiting in the inbox' : ' prepared by the AI assistant, waiting'}</span>
                </span>
              )}
            </span>,
          ])}
        </nav>
      <main className="panel">
        {welcome && <Welcome onStart={start} onOpen={select} onClose={closeWelcome} />}
        {settings && !welcome && (
          <Here.Provider value={SETTINGS}>
            <SettingsPanel onClose={() => setSettings(false)} backTo={TABS.find((t) => t.id === tab)?.label ?? 'the panels'} />
          </Here.Provider>
        )}
        {TABS.map((t) => (
          <div
            key={t.id}
            id={`panel-${t.id}`}
            className="panel-slot"
            role="tabpanel"
            aria-label={t.label}
            hidden={welcome || settings || tab !== t.id}
          >
            <AiFlagList panel={t.label} />
            <Here.Provider value={HERE[t.id]}>
              <PanelBoundary name={t.label}>{(others || tab === t.id) && <t.Panel />}</PanelBoundary>
            </Here.Provider>
          </div>
        ))}
      </main>
      </div>
    </div>
  );
}

const STARTS: { tab: Tab; example: ExampleTarget; title: string; desc: string; sample: string }[] = [
  {
    tab: 'http',
    example: 'http',
    title: 'Send an HTTP request',
    desc: 'A REST client with tabs, history, auth, cURL import and variables.',
    sample: 'GET https://httpbin.org/get?hello=conduit',
  },
  {
    tab: 'grpc',
    example: 'grpc',
    title: 'Call gRPC with reflection',
    desc: 'No .proto files needed: Conduit asks the server which services it has.',
    sample: 'grpcb.in:9000  ->  addsvc.Add/Sum',
  },
  {
    tab: 'redis',
    example: 'redis',
    title: 'Connect to Redis or a database',
    desc: 'Browse Redis keys by prefix, or query Postgres, MySQL, MongoDB and ClickHouse in DB.',
    sample: 'redis://127.0.0.1:6379  ·  list keys',
  },
  {
    tab: 'utils',
    example: 'utils',
    title: 'Build a signing recipe',
    desc: 'Chain encode, hash, sign and encrypt steps, then reuse the result as a request variable.',
    sample: 'HMAC-SHA256 of a string, as hex',
  },
];

/** When to reach for it, and what that saves. */
const WHEN: { when: string; then: string; tab: Tab; open: string }[] = [
  { when: 'Something is broken', then: 'The request, the rows behind it and the log of the same minute, side by side. No terminal, database client and browser to go back and forth between.', tab: 'logs', open: 'Open Logs' },
  { when: 'Before you release', then: 'What a flood of requests does to it, which weak spots its code and site have, whether its pipelines are green.', tab: 'safety', open: 'Open Safety' },
  { when: 'You work with an AI', then: 'It reads what you allow and keeps tasks and notes, so a new conversation goes on where the last one stopped. You do not explain it all again.', tab: 'ai', open: 'Open the AI panel' },
];

function Welcome({
  onStart,
  onOpen,
  onClose,
}: {
  onStart: (tab: Tab, example: ExampleTarget) => void;
  onOpen: (tab: Tab) => void;
  onClose: () => void;
}) {
  return (
    <div className="welcome">
      <div className="welcome-inner">
        <div className="welcome-kicker">Welcome to Conduit</div>
        <h1>Everything you check a backend with, in one window.</h1>
        <p className="welcome-lead">
          Send a request, look in the database, follow the log, see the deploy: without changing apps, and with each request, query and connection kept for the next time.
        </p>
        <div className="welcome-when">
          {WHEN.map((w) => (
            <div key={w.when}>
              <b>{w.when}</b>
              <span>{w.then}</span>
              <button type="button" className="btn-link" onClick={() => onOpen(w.tab)}>
                {w.open} →
              </button>
            </div>
          ))}
        </div>
        <h2>Try one now</h2>
        <div className="welcome-cards">
          {STARTS.map((s) => (
            <button type="button" key={s.title} className="welcome-card" onClick={() => onStart(s.tab, s.example)}>
              <div className="welcome-card-top">
                <span className="tile" data-tone={HERE[s.tab].tone} aria-hidden>
                  <Icon name={s.tab} />
                </span>
                <span className="welcome-card-title">{s.title}</span>
                <span className="welcome-card-go">Try it →</span>
              </div>
              <div className="welcome-card-desc">{s.desc}</div>
              <code>{s.sample}</code>
            </button>
          ))}
        </div>
        <section className="welcome-ai" aria-label="Use it with an AI assistant">
          <div className="grow">
            <div className="welcome-card-title">Use it with an AI assistant</div>
            <ol className="welcome-ai-steps">
              <li>
                In the AI panel's Connect page, pick your assistant (Claude Code, Codex, Cursor, Claude Desktop, Antigravity) and <b>Connect</b> it.
              </li>
              <li>Open a new session of your assistant: it finds Conduit when a session starts.</li>
              <li>
                It starts with Conduit's briefing (its hooks tell it to; in Claude Code, <code>/mcp__conduit__start</code>): your instructions, what Notes holds and your tasks. End with{' '}
                <code>/mcp__conduit__wrap-up</code> in Claude Code, or ask any assistant to wrap up in Conduit.
              </li>
            </ol>
            <div className="welcome-tip">It reads only what you let it, every change waits for you, and the AI panel shows everything it did: tasks, notes, questions, rules.</div>
            <div className="welcome-tip">
              Do you also use Henchmen? Conduit is what the agents know and what there is to do; Henchmen is who does it and how. What waits for your yes there shows in the Overview here.
            </div>
          </div>
          <button
            type="button"
            className="btn-primary"
            onClick={() => {
              onOpen('ai');
              // the panel is there once selected: then its Connect page
              setTimeout(() => window.dispatchEvent(new CustomEvent('conduit:ai-page', { detail: { page: 'connect' } })), 0);
            }}
          >
            Connect an assistant →
          </button>
        </section>
        <div className="welcome-tips">
          <div>
            <div className="welcome-tip-title">Tabs everywhere</div>
            <div className="welcome-tip">
              Each panel keeps several requests open. <kbd>{MOD}K</kbd> goes to any panel by name; <kbd>{MOD}1</kbd> to{' '}
              <kbd>{MOD}0</kbd> open the first ten.
            </div>
          </div>
          <div>
            <div className="welcome-tip-title">Variables</div>
            <div className="welcome-tip">
              Type <code>{'{{name}}'}</code> in any HTTP or gRPC field. Environments switch the values, e.g. dev and prod.
            </div>
          </div>
          <div>
            <div className="welcome-tip-title">Your data stays local</div>
            <div className="welcome-tip">Everything is saved on this machine: your requests and connections in conduit-data.json, their secrets in the Keychain, the AI panel in conduit-ai.db. Reset data, in Settings, clears the requests, connections and secrets.</div>
          </div>
        </div>
        <div className="welcome-foot">
          <span>Also here:</span>
          {(
            [
              ['db', 'DB'],
              ['ws', 'WebSocket / SSE'],
              ['kafka', 'Kafka'],
              ['pulsar', 'Pulsar'],
              ['webhook', 'Webhook capture'],
              ['flow', 'Flows'],
              ['logs', 'Logs'],
              ['metrics', 'Metrics'],
              ['config', 'Config'],
              ['diag', 'Network diagnostics'],
              ['deploy', 'Deploy'],
              ['commands', 'Commands'],
              ['load', 'Load tests'],
              ['safety', 'Safety checks'],
            ] as const
          ).map(([id, label]) => (
            <button type="button" key={id} className="btn-link" onClick={() => onOpen(id)}>
              {label}
            </button>
          ))}
          <span className="spacer" />
          <button type="button" className="btn-secondary" onClick={onClose}>
            Skip, go to the app
          </button>
        </div>
      </div>
    </div>
  );
}

function StoreAlert() {
  const { failure, retry } = useStoreFailure();
  const { notice, dismiss } = useStoreNotice();
  return (
    <>
      {failure && (
        <div className="store-alert" role="alert">
          <span>Your data is not being saved to disk, so changes would be lost on restart: {failure}</span>
          <button type="button" className="btn-secondary" onClick={retry}>
            Retry
          </button>
        </div>
      )}
      {notice && (
        <div className="store-alert store-notice" role="status">
          <span>{notice}</span>
          <button type="button" className="btn-secondary" onClick={dismiss}>
            Dismiss
          </button>
        </div>
      )}
    </>
  );
}
