import { createContext, useContext, type ReactNode } from 'react';

/** Line drawings on a 24 by 24 field, one for each panel, page and tool. */
const DRAWN: Record<string, ReactNode> = {
  // panels
  http: <><circle cx="12" cy="12" r="9" /><path d="M3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18" /></>,
  grpc: <><path d="M4 8h13M13 4l4 4-4 4" /><path d="M20 16H7M11 12l-4 4 4 4" /></>,
  ws: <path d="M13 2 5 14h6l-1 8 8-12h-6z" />,
  webhook: <><path d="M12 3v11M8 10l4 4 4-4" /><path d="M4 14v5a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-5" /></>,
  db: <><ellipse cx="12" cy="5.5" rx="8" ry="3" /><path d="M4 5.5v13c0 1.7 3.6 3 8 3s8-1.3 8-3v-13M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3" /></>,
  redis: <><circle cx="8" cy="15" r="5" /><path d="m11.5 11.5 8-8M16 7l3 3" /></>,
  kafka: <><circle cx="6" cy="12" r="2.5" /><circle cx="17" cy="5.5" r="2.5" /><circle cx="17" cy="18.5" r="2.5" /><path d="m8.2 10.8 6.6-4M8.2 13.2l6.6 4" /></>,
  pulsar: <><circle cx="12" cy="12" r="2" /><path d="M8 8a5.7 5.7 0 0 0 0 8M16 8a5.7 5.7 0 0 1 0 8M5 5a10 10 0 0 0 0 14M19 5a10 10 0 0 1 0 14" /></>,
  logs: <path d="M4 6h16M4 10.5h11M4 15h16M4 19.5h7" />,
  metrics: <><path d="M4 4v16h16" /><path d="m8 15 4-5 3 3 5-7" /></>,
  config: <><path d="M4 7h9M17 7h3M4 17h3M11 17h9" /><circle cx="15" cy="7" r="2" /><circle cx="9" cy="17" r="2" /></>,
  diag: <path d="M3 12h4l3-8 4 16 3-8h4" />,
  deploy: <><path d="M12 15V4M8 8l4-4 4 4" /><path d="m4 14 8 5 8-5" /></>,
  commands: <><rect x="3" y="4" width="18" height="16" rx="2.5" /><path d="m7 9 3 3-3 3M13 15h4" /></>,
  load: <><path d="M4 18a9 9 0 1 1 16 0" /><path d="m12 14 4-5" /></>,
  safety: <><path d="M12 3 5 6v5c0 5 3 8 7 10 4-2 7-5 7-10V6z" /><path d="m9 12 2 2 4-4" /></>,
  utils: <><path d="M14.5 6.5a4 4 0 0 0-5 5L4 17l3 3 5.5-5.5a4 4 0 0 0 5-5L15 12l-3-3z" /></>,
  ai: <><path d="M20 12a8 8 0 0 1-8 8H4l1.7-3A8 8 0 1 1 20 12z" /><path d="M9 11v2M15 11v2" /></>,
  settings: <><circle cx="12" cy="12" r="3" /><path d="M12 3v3M12 18v3M3 12h3M18 12h3M5.6 5.6l2.1 2.1M16.3 16.3l2.1 2.1M18.4 5.6l-2.1 2.1M7.7 16.3l-2.1 2.1" /></>,
  flow: <><circle cx="5" cy="6" r="2.5" /><circle cx="19" cy="18" r="2.5" /><path d="M7.5 6H15a3 3 0 0 1 0 6H9a3 3 0 0 0 0 6h7.5" /></>,
  yes: <path d="m5 12.5 4.5 4.5L19 7.5" />,
  warn: <><path d="M12 4 2.5 20h19z" /><path d="M12 10v4.5M12 17.2v.1" /></>,
  no: <path d="m6.5 6.5 11 11M17.5 6.5l-11 11" />,
  // pages of the AI panel
  overview: <><rect x="4" y="4" width="7" height="9" rx="1.5" /><rect x="4" y="16" width="7" height="4" rx="1.5" /><rect x="14" y="4" width="6" height="4" rx="1.5" /><rect x="14" y="11" width="6" height="9" rx="1.5" /></>,
  inbox: <><path d="M4 13 7 5h10l3 8v5a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2z" /><path d="M4 13h5l1 2h4l1-2h5" /></>,
  tasks: <><path d="m4 6 1.5 1.5L8 5M4 13l1.5 1.5L8 12M4.5 19h3" /><path d="M12 6h8M12 13h8M12 19h8" /></>,
  notes: <><path d="M6 3h9l4 4v14H6z" /><path d="M9.5 11h6M9.5 15h6" /></>,
  sources: <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />,
  web: <><circle cx="11" cy="11" r="6.5" /><path d="m16 16 4.5 4.5" /></>,
  code: <path d="m8 7-5 5 5 5M16 7l5 5-5 5M13.5 5l-3 14" />,
  media: <><rect x="3" y="5" width="18" height="14" rx="2.5" /><circle cx="8.5" cy="10" r="1.5" /><path d="m4 18 6-5 3 2 3-3 5 5" /></>,
  rules: <><path d="M12 4v16M8 20h8M5 7h14" /><path d="m5 7-2.5 6h5zM19 7l-2.5 6h5z" /></>,
  skills: <><path d="M5 4h13v16H7a2 2 0 0 1-2-2z" /><path d="M5 18a2 2 0 0 1 2-2h11M9 8h5" /></>,
  agents: <><circle cx="9" cy="8" r="3.5" /><path d="M3 20c0-4 2.5-6 6-6s6 2 6 6" /><path d="M16 5a3.5 3.5 0 0 1 0 6.5M18 14.5c2 .8 3 2.7 3 5.5" /></>,
  claude: <path d="M9 3v5M15 3v5M6 8h12v3a6 6 0 0 1-12 0zM12 17v4" />,
  connect: <><path d="M10 14a4 4 0 0 0 6 0l3-3a4 4 0 0 0-6-6l-1 1" /><path d="M14 10a4 4 0 0 0-6 0l-3 3a4 4 0 0 0 6 6l1-1" /></>,
  sessions: <><path d="M4 5h16v11H11l-4 4v-4H4z" /><path d="M8 9h8M8 12h5" /></>,
  activity: <><circle cx="12" cy="12" r="9" /><path d="M12 7v5l3.5 2" /></>,
  bin: <path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5" />,
  // tools and checks
  recipe: <><circle cx="5" cy="12" r="2" /><circle cx="12" cy="12" r="2" /><circle cx="19" cy="12" r="2" /><path d="M7 12h3M14 12h3" /></>,
  jwt: <><rect x="3" y="6" width="18" height="12" rx="2.5" /><circle cx="8.5" cy="12" r="2" /><path d="M13.5 10.5h4M13.5 13.5h4" /></>,
  swap: <path d="M4 9h15M15 5l4 4-4 4M20 16H5M9 12l-4 4 4 4" />,
  hex: <path d="M9 4 7 20M17 4l-2 16M4 9h17M3 15h17" />,
  braces: <path d="M9 4H8a2 2 0 0 0-2 2v4l-2 2 2 2v4a2 2 0 0 0 2 2h1M15 4h1a2 2 0 0 1 2 2v4l2 2-2 2v4a2 2 0 0 1-2 2h-1" />,
  calendar: <><rect x="4" y="5" width="16" height="15" rx="2" /><path d="M4 10h16M8 3v4M16 3v4" /></>,
  id: <><rect x="3" y="5" width="18" height="14" rx="2.5" /><path d="M8 9v6M12 9v6M12 9h2a3 3 0 0 1 0 6h-2" /></>,
  dice: <><rect x="4" y="4" width="16" height="16" rx="3" /><path d="M9 9h.01M15 9h.01M12 12h.01M9 15h.01M15 15h.01" strokeWidth="2.5" /></>,
  port: <><rect x="3" y="8" width="7" height="8" rx="1.5" /><rect x="14" y="8" width="7" height="8" rx="1.5" /><path d="M10 12h4" /></>,
  lock: <><rect x="5" y="11" width="14" height="9" rx="2" /><path d="M8 11V8a4 4 0 0 1 8 0v3" /></>,
};
const SAME: Record<string, string> = {
  base64: 'swap', url: 'connect', json: 'braces', vars: 'braces', time: 'activity', cron: 'calendar', uuid: 'id', random: 'dice', tcp: 'port', tls: 'lock', dns: 'http', health: 'diag',
};

/** Colour says which group a thing belongs to (`--tone`, in style.css). */
const TONES: Record<string, string> = {
  Requests: 'blue', Data: 'purple', Observe: 'cyan', Operate: 'orange', Tools: 'pink', Assistant: 'accent',
  Work: 'accent', Library: 'blue', 'How it works': 'purple', History: 'cyan',
  Recipes: 'accent', 'Decode & format': 'blue', Time: 'orange', Generate: 'purple', 'Network checks': 'cyan',
};
export const toneOf = (group: string) => TONES[group];

export function Icon({ name, tone }: { name: string; tone?: string }) {
  return (
    <svg className="icon" data-tone={tone} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
      {DRAWN[SAME[name] ?? name]}
    </svg>
  );
}

/** Which panel, page or tool this is: its title and its empty places show that icon. */
export const Here = createContext<{ icon: string; tone?: string } | null>(null);

/** The icon of where one is, on a tile of its colour: beside a title, or large in an empty place. */
export function HereIcon({ large }: { large?: boolean }) {
  const here = useContext(Here);
  if (!here) return null;
  return (
    <span className={`tile ${large ? 'tile-large' : ''}`} data-tone={here.tone}>
      <Icon name={here.icon} />
    </span>
  );
}
