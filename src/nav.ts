/** Going from one panel to another: App gives the way to bring a panel forward, and a panel
 *  asks for another by its id or label (Deploy opening a pod's log in Logs). */

type Go = (panel: string) => string | null;
let go: Go | null = null;

export function setNavigator(fn: Go) {
  go = fn;
}

/** Bring a panel forward; its label, or null when there is no such panel. */
export function goTo(panel: string): string | null {
  return go?.(panel) ?? null;
}

/** A source for the Logs panel to open at once (its form's fields). */
export const OPEN_LOG = 'conduit:open-log';

export function openLog(form: Record<string, unknown>) {
  window.dispatchEvent(new CustomEvent(OPEN_LOG, { detail: form }));
  goTo('logs');
}

/** A saved HTTP request for the HTTP panel to open, by its name. */
export const OPEN_REQUEST = 'conduit:open-request';

export function openRequest(name: string) {
  window.dispatchEvent(new CustomEvent(OPEN_REQUEST, { detail: name }));
  goTo('http');
}

/** A saved gRPC call for the gRPC panel to open, by its name. */
export const OPEN_GRPC_REQUEST = 'conduit:open-grpc-request';

export function openGrpcRequest(name: string) {
  goTo('grpc');
  // after the panel is shown, so its listener gets it in place
  window.dispatchEvent(new CustomEvent(OPEN_GRPC_REQUEST, { detail: name }));
}

/** A request for the HTTP panel to open in a new tab: a captured webhook call to send on to a
 *  local service. `headers` are `name: value` lines; `authorization` goes into the tab's auth,
 *  which is never kept on disk. */
export const OPEN_HTTP = 'conduit:open-http';

export interface OpenHttp {
  method: string;
  url: string;
  headers: string;
  authorization?: string;
  body: string;
}

export function openHttp(req: OpenHttp) {
  goTo('http');
  // after the panel is shown, so its listener (mounted with every panel) gets it in place
  window.dispatchEvent(new CustomEvent(OPEN_HTTP, { detail: req }));
}
