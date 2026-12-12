import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api, isDesktop, isLive, onLinksChanged, onTaskChanged } from "./backend";

/** The page as kalypso-server serves it: its index.html carries the transport marker. */
function servedByKalypsoServer() {
  vi.stubGlobal("document", {
    querySelector: (sel: string) => (sel === 'meta[name="kalypso-transport"]' ? { content: "http" } : null),
  });
}

/** A stand-in for the browser's EventSource that the test can push events through. */
class FakeEventSource {
  static CLOSED = 2;
  static opened: FakeEventSource[] = [];
  onmessage: ((m: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  readyState = 1;
  closed = false;
  constructor(readonly url: string) {
    FakeEventSource.opened.push(this);
  }
  close() {
    this.closed = true;
  }
  send(event: string, payload: unknown) {
    this.onmessage?.({ data: JSON.stringify({ event, payload }) });
  }
}

const reply = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

describe("served by kalypso-server", () => {
  beforeEach(servedByKalypsoServer);
  afterEach(() => vi.unstubAllGlobals());

  it("runs on the live core, outside the desktop app", () => {
    expect(isLive()).toBe(true);
    expect(isDesktop()).toBe(false);
  });

  it("sends a command to the server with the arguments invoke would send, and resolves with its answer", async () => {
    const fetch = vi.fn(async () => reply(200, { ns: "work", monthly_limit: 5 }));
    vi.stubGlobal("fetch", fetch);
    await expect(api.budgetSet("work", 5, 0.8)).resolves.toEqual({ ns: "work", monthly_limit: 5 });
    expect(fetch).toHaveBeenCalledWith(
      "/api/budget_set",
      expect.objectContaining({ method: "POST", body: JSON.stringify({ ns: "work", monthlyLimit: 5, alertAt: 0.8 }) }),
    );
  });

  it("rejects with the core's error, as invoke does", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => reply(400, { code: "not_found", message: "namespace nope" })));
    await expect(api.budgetSet("nope", 5, 0.8)).rejects.toEqual({ code: "not_found", message: "namespace nope" });
  });

  it("delivers core events from the server's event stream until unsubscribed", async () => {
    FakeEventSource.opened = [];
    vi.stubGlobal("EventSource", FakeEventSource);
    const tasks: string[] = [];
    const links: string[] = [];
    const offTasks = await onTaskChanged((ns) => tasks.push(ns));
    const offLinks = await onLinksChanged((ns) => links.push(ns));
    // One stream for every listener: browsers allow only a few connections per server.
    expect(FakeEventSource.opened.map((s) => s.url)).toEqual(["/api/events"]);
    const stream = FakeEventSource.opened[0];

    stream.send("task://changed", "work");
    stream.send("links://changed", "lab");
    offTasks();
    stream.send("task://changed", "personal");
    expect(tasks).toEqual(["work"]);
    expect(links).toEqual(["lab"]);
    expect(stream.closed).toBe(false);
    offLinks();
    expect(stream.closed).toBe(true);
  });

  it("keeps other listeners when one unsubscribes twice", async () => {
    FakeEventSource.opened = [];
    vi.stubGlobal("EventSource", FakeEventSource);
    const got: string[] = [];
    const offFirst = await onTaskChanged(() => {});
    offFirst();
    const offSecond = await onTaskChanged((ns) => got.push(ns));
    offFirst();
    FakeEventSource.opened[FakeEventSource.opened.length - 1].send("task://changed", "work");
    expect(got).toEqual(["work"]);
    offSecond();
  });

  it("opens the event stream again after the server refused it", async () => {
    vi.useFakeTimers();
    FakeEventSource.opened = [];
    vi.stubGlobal("EventSource", FakeEventSource);
    const got: string[] = [];
    const off = await onTaskChanged((ns) => got.push(ns));
    const first = FakeEventSource.opened[FakeEventSource.opened.length - 1];
    first.readyState = FakeEventSource.CLOSED;
    first.onerror?.();
    vi.advanceTimersByTime(3000);
    const second = FakeEventSource.opened[FakeEventSource.opened.length - 1];
    expect(second).not.toBe(first);
    second.send("task://changed", "work");
    expect(got).toEqual(["work"]);
    off();
    vi.useRealTimers();
  });

  it("tells a browser without a session how to sign in", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("", { status: 401 })));
    await expect(api.coreInfo()).rejects.toMatchObject({ code: "signed_out", message: expect.stringMatching(/sign-in link/) });
  });
});

describe("in a plain browser", () => {
  it("runs on sample data", () => {
    expect(isLive()).toBe(false);
    expect(isDesktop()).toBe(false);
  });
});
