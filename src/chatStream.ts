/**
 * Small pieces of the Ask page that don't need React: following a reply as it is written,
 * reading the files attached to a message, and the chats kept in browser storage before they
 * moved to the core (#88).
 */

/** A reply being written: the text so far, after the run's stored event `after`. */
export interface Stream { run_id: string; after: number; text: string }

/** A piece of a reply from the core (`AgentDelta`). */
export interface Delta { run_id: string; after: number; text: string }

/**
 * Add a piece to the reply being written. `stored` is the id of the newest stored event seen for
 * the run: a piece written before it belongs to text that is already in, so it is dropped. A piece
 * after a newer stored event starts a new reply.
 */
export function applyDelta(cur: Stream | null, d: Delta, stored: number): Stream | null {
  if (d.after < stored) return cur;
  if (cur && cur.run_id === d.run_id && cur.after === d.after) return { ...cur, text: cur.text + d.text };
  if (cur && cur.run_id === d.run_id && d.after < cur.after) return cur;
  return { run_id: d.run_id, after: d.after, text: d.text };
}

/** A stored event arrived: the reply being written ends when anything newer than its start is stored. */
export function settle(cur: Stream | null, e: { id: number; run_id: string }): Stream | null {
  if (!cur) return cur;
  return e.run_id !== cur.run_id || e.id > cur.after ? null : cur;
}

/** Where the composer starts the list of files it attached (see `Composer` and `chats::ATTACHED`). */
export const ATTACHED = "\n\nAttached files, in your sandbox";

export interface Attachment { path: string; kind: string; name: string }

/** A sent message as what you wrote and the files that went with it. */
export function splitAttachments(message: string): { text: string; files: Attachment[] } {
  const at = message.indexOf(ATTACHED);
  if (at < 0) return { text: message, files: [] };
  const files: Attachment[] = [];
  for (const line of message.slice(at + ATTACHED.length).split("\n")) {
    const m = /^- (.+) \((image|PDF|file), (.+)\)$/.exec(line.trim());
    if (m) files.push({ path: m[1], kind: m[2], name: m[3] });
  }
  if (!files.length) return { text: message, files };
  const text = message.slice(0, at).trim();
  return { text: text === "Have a look at the attached files." ? "" : text, files };
}

/** The chats a namespace kept in browser storage before #88, read once to move them to the core. */
export const legacyChatsKey = (ns: string) => `kalypso.chats.${ns}`;

export function readLegacyChats(ns: string, storage: Pick<Storage, "getItem"> | undefined = globalThis.localStorage): { title: string; since: string }[] | null {
  try {
    const raw = storage?.getItem(legacyChatsKey(ns));
    if (!raw) return null;
    const v = JSON.parse(raw);
    if (!Array.isArray(v)) return null;
    return v
      .filter((c) => c && typeof c === "object" && typeof c.since === "string")
      .map((c) => ({ title: typeof c.title === "string" ? c.title : "", since: c.since }));
  } catch {
    return null;
  }
}

// ---------- Context attached to a message (#88) ----------

/** Where the composer starts the context it attached: terminal output, tasks, pasted text (see `chats::CONTEXT`). */
export const CONTEXT = "\n\nContext attached by the user:";

export interface Context { kind: "terminal" | "task" | "text"; label: string; body: string }

const esc = (s: string) => s.replace(/"/g, "'").replace(/\n/g, " ");

/** The message with its context after it, in blocks the agent can tell apart. */
export function withContext(message: string, context: Context[]): string {
  if (!context.length) return message;
  const blocks = context.map((c) => `\n<context kind="${c.kind}" label="${esc(c.label)}">\n${c.body.replace(/<\/context>/g, "<\\/context>")}\n</context>`);
  return `${message || "Have a look at the attached context."}${CONTEXT}${blocks.join("")}`;
}

/** A sent message as what you wrote, the files and the context that went with it. */
export function splitMessage(message: string): { text: string; files: Attachment[]; context: Context[] } {
  const { text: rest, files } = splitAttachments(message);
  const at = rest.indexOf(CONTEXT);
  if (at < 0) return { text: rest, files, context: [] };
  const context: Context[] = [];
  const re = /<context kind="(terminal|task|text)" label="([^"]*)">\n([\s\S]*?)\n<\/context>/g;
  for (let m; (m = re.exec(rest.slice(at))); ) context.push({ kind: m[1] as Context["kind"], label: m[2], body: m[3].replace(/<\\\/context>/g, "</context>") });
  if (!context.length) return { text: rest, files, context };
  const text = rest.slice(0, at).trim();
  return { text: text === "Have a look at the attached context." ? "" : text, files, context };
}
