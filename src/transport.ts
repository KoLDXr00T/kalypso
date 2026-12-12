// How the UI reaches the KALYPSO core: Tauri IPC in the desktop app, HTTP when kalypso-server
// serves the page (a browser, KALYPSO in a container), or nothing at all in `npm run dev`,
// where the app runs on sample data.

import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen as tauriListen, type EventCallback, type UnlistenFn } from "@tauri-apps/api/event";

export type Mode = "desktop" | "server" | "mock";

/** kalypso-server marks the index.html it serves with `<meta name="kalypso-transport" content="http">`. */
export function mode(): Mode {
  if (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) return "desktop";
  const marker = typeof document !== "undefined" ? (document.querySelector('meta[name="kalypso-transport"]') as HTMLMetaElement | null) : null;
  return marker?.content === "http" ? "server" : "mock";
}

/** Run a core command. Same arguments, answers and errors (`{ code, message }`) everywhere. */
export async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (mode() !== "server") return tauriInvoke<T>(cmd, args);
  const res = await fetch(`/api/${cmd}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(args ?? {}),
  });
  if (res.status === 401) {
    // The session expired or the token changed: sign in again.
    if (typeof location !== "undefined" && location.pathname !== "/login") location.assign("/login");
    throw SIGNED_OUT;
  }
  const body = await res.json().catch(() => null);
  if (res.ok) return body as T;
  throw body ?? `${cmd} failed (HTTP ${res.status})`;
}

const SIGNED_OUT = {
  code: "signed_out",
  message: "This browser isn't signed in to KALYPSO. Open the sign-in link kalypso-server printed when it started.",
};

// ---------- Events ----------

const listeners = new Map<string, Set<EventCallback<unknown>>>();
let stream: EventSource | null = null;

/** Follow a core event (`task://changed`, …). Resolves to the function that stops following it. */
export async function listen<T>(event: string, handler: EventCallback<T>): Promise<UnlistenFn> {
  if (mode() !== "server") return tauriListen<T>(event, handler);
  const set = listeners.get(event) ?? new Set();
  listeners.set(event, set);
  const h = handler as EventCallback<unknown>;
  set.add(h);
  stream ??= openStream();
  return () => {
    set.delete(h);
    // Only drop the event's set if it's still this one: a second call mustn't drop newer listeners.
    if (!set.size && listeners.get(event) === set) listeners.delete(event);
    // Nobody listening: let the connection go.
    if (!listeners.size && stream) {
      stream.close();
      stream = null;
    }
  };
}

/**
 * One stream for every listener (browsers allow only a few connections per server). A dropped
 * connection reconnects by itself, but one the server refused or answered with an error (a
 * restart, a proxy's 502) stays closed: open it again a few seconds later, while anyone listens.
 */
function openStream(): EventSource {
  const es = new EventSource("/api/events");
  es.onerror = () => {
    if (es.readyState !== EventSource.CLOSED) return;
    setTimeout(() => {
      if (stream === es && listeners.size) stream = openStream();
    }, 3000);
  };
  es.onmessage = (m) => {
    let frame: { event: string; payload: unknown };
    try {
      frame = JSON.parse(m.data);
    } catch {
      return;
    }
    for (const h of listeners.get(frame.event) ?? []) h({ event: frame.event, id: 0, payload: frame.payload });
  };
  return es;
}
