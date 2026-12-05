import { useEffect, useRef, useState } from "react";
import type { MemoryGraph as Graph } from "../bindings/MemoryGraph";

/**
 * Memories as a living network (#129). Each memory is a node (solid when shared, a dashed ring
 * when private, its halo breathing more the more it's recalled), linked by curved lines to the
 * memories it shares the most with; agents are hexagons tied to what they saved. Signals fire
 * along the links now and then, and in a burst from a memory you hover. A small force layout on
 * a canvas settles and fits the frame; drag nodes, drag the background to pan, scroll to zoom,
 * click a memory to open it. With reduced motion it lays out once and stays still.
 */

interface Sim {
  id: string;
  kind: string;
  label: string;
  shared: boolean;
  recalled: number;
  r: number;
  x: number;
  y: number;
  vx: number;
  vy: number;
  pinned: boolean;
  phase: number;
}

interface Link {
  a: number;
  b: number;
  saved: boolean;
  strength: number;
  /** Which side the curve bows to. */
  bow: number;
}

interface Pulse {
  link: number;
  /** 0 → 1 along the link, from `from`. */
  t: number;
  from: number;
  speed: number;
}

interface Ripple {
  x: number;
  y: number;
  t: number;
}

interface Hover {
  label: string;
  kind: string;
  shared: boolean;
  recalled: number;
  links: number;
  /** A topic's name, when the hover is over a topic bubble. */
  title?: string;
  x: number;
  y: number;
}

/** A theme colour, fully resolved (tokens can be built from other tokens with var() and color-mix()). */
let probe: HTMLSpanElement | null = null;
const css = (name: string, fallback: string) => {
  if (!probe || !probe.isConnected) {
    probe = document.createElement("span");
    probe.style.display = "none";
    document.body.appendChild(probe);
  }
  probe.style.color = `var(${name}, ${fallback})`;
  return getComputedStyle(probe).color || fallback;
};
const reduced = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;
/** A stable small number from a string, so curves bow the same way every time. */
const hash = (s: string) => [...s].reduce((h, c) => (h * 31 + c.charCodeAt(0)) | 0, 7);

/** Any CSS colour (hex, rgb(), color-mix(), names) as its red, green and blue, read off a pixel. */
const rgbCache = new Map<string, string>();
function rgbOf(color: string) {
  let v = rgbCache.get(color);
  if (v === undefined) {
    const c = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
    v = "";
    if (c) {
      c.fillStyle = color;
      c.fillRect(0, 0, 1, 1);
      const [r, g, b, al] = c.getImageData(0, 0, 1, 1).data;
      if (al > 0) v = `${r}, ${g}, ${b}`;
    }
    rgbCache.set(color, v);
  }
  return v;
}

/** A colour with an alpha, for trails and fades. */
function withAlpha(color: string, a: number) {
  const rgb = rgbOf(color);
  return rgb ? `rgba(${rgb}, ${a})` : color;
}

export function MemoryGraph({ graph, onOpen }: { graph: Graph; onOpen: (id: string) => void }) {
  const wrap = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const [hover, setHover] = useState<Hover | null>(null);

  useEffect(() => {
    const el = canvas.current;
    const box = wrap.current;
    if (!el || !box) return;
    const ctx = el.getContext("2d")!;
    const still = reduced();
    let w = box.clientWidth;
    let h = box.clientHeight;
    const dpr = window.devicePixelRatio || 1;
    const size = () => {
      w = box.clientWidth;
      h = box.clientHeight;
      el.width = w * dpr;
      el.height = h * dpr;
      el.style.width = `${w}px`;
      el.style.height = `${h}px`;
    };
    size();

    // Start on a spiral, so the layout unfolds the same way each time.
    const n = graph.nodes.length;
    const nodes: Sim[] = graph.nodes.map((g, i) => {
      const a = i * 2.39996;
      const d = 30 + Math.sqrt(i) * 28;
      return {
        id: g.id, kind: g.kind, label: g.label, shared: g.scope !== "agent", recalled: Math.max(0, g.weight - 1),
        // On-screen sizes in pixels, the same at any zoom.
        r: g.kind === "agent" ? 7 : 2.6 + Math.min(4.5, Math.sqrt(g.weight) * 1.4),
        x: Math.cos(a) * d, y: Math.sin(a) * d, vx: 0, vy: 0, pinned: false,
        phase: (Math.abs(hash(g.id)) % 628) / 100,
      };
    });
    const at = new Map(nodes.map((s, i) => [s.id, i]));
    const links: Link[] = graph.edges
      .map((e) => ({ a: at.get(e.from)!, b: at.get(e.to)!, saved: e.kind === "saved", strength: e.strength, bow: hash(e.from + e.to) % 2 ? 1 : -1 }))
      .filter((l) => l.a !== undefined && l.b !== undefined);
    const byNode = new Map<number, number[]>();
    links.forEach((l, i) => {
      for (const end of [l.a, l.b]) {
        if (!byNode.has(end)) byNode.set(end, []);
        byNode.get(end)!.push(i);
      }
    });
    const related = links.map((l, i) => (l.saved ? -1 : i)).filter((i) => i >= 0);
    // With many memories, who saved what shows only for what you point at.
    const busy = nodes.filter((p) => p.kind === "memory").length > 40;
    const agentIdx = nodes.map((p, i) => (p.kind === "agent" ? i : -1)).filter((i) => i >= 0);
    // Many links: each a little fainter, so the whole stays readable.
    const density = Math.min(1, Math.sqrt(40 / Math.max(1, related.length)));

    // Topic clusters: label propagation over related links (deterministic: nodes in order, ties
    // to the smallest label), so each group of closely linked memories gets one id.
    const cluster = nodes.map((_, i) => i);
    for (let round = 0; round < 12; round++) {
      let changed = false;
      for (let i = 0; i < n; i++) {
        if (nodes[i].kind !== "memory") continue;
        const votes = new Map<number, number>();
        for (const li of byNode.get(i) ?? []) {
          const l = links[li];
          if (l.saved) continue;
          const other = l.a === i ? l.b : l.a;
          votes.set(cluster[other], (votes.get(cluster[other]) ?? 0) + 0.5 + l.strength);
        }
        let best = cluster[i];
        let top = -1;
        for (const [c, v] of votes) if (v > top || (v === top && c < best)) { top = v; best = c; }
        if (best !== cluster[i]) { cluster[i] = best; changed = true; }
      }
      if (!changed) break;
    }
    const members = new Map<number, number[]>();
    nodes.forEach((p, i) => { if (p.kind === "memory") { if (!members.has(cluster[i])) members.set(cluster[i], []); members.get(cluster[i])!.push(i); } });
    // A cluster's label: the word its memories use most that the rest use least.
    const STOP = new Set("the and for with this that are was from into not but you your our its has have had use uses used run runs can will should when then than them they all any only one two via per out off also more most some such each after before over about fact what which where".split(" "));
    const tokens = (t: string) => t.toLowerCase().split(/[^a-z0-9_]+/).filter((x) => x.length > 2 && !STOP.has(x) && !/^\d+$/.test(x));
    const df = new Map<string, number>();
    nodes.forEach((p) => { if (p.kind === "memory") for (const t of new Set(tokens(p.label))) df.set(t, (df.get(t) ?? 0) + 1); });
    const labelled = [...members.entries()].filter(([, m]) => m.length >= 4).map(([id, m]) => {
      const tf = new Map<string, number>();
      for (const i of m) for (const t of new Set(tokens(nodes[i].label))) tf.set(t, (tf.get(t) ?? 0) + 1);
      let label = "";
      let score = 0;
      for (const [t, c] of tf) {
        const sc = (c / m.length) * Math.log(1 + n / (df.get(t) ?? 1));
        if (c >= 2 && sc > score) { score = sc; label = t; }
      }
      return { id, members: m, label: label.toUpperCase() };
    });
    // One topic split in two is still one topic: clusters with the same label join.
    const byLabel = new Map<string, { id: number; members: number[]; label: string }>();
    const clusters: { id: number; members: number[]; label: string }[] = [];
    for (const c of labelled) {
      const same = c.label ? byLabel.get(c.label) : undefined;
      if (same) same.members.push(...c.members);
      else {
        clusters.push(c);
        if (c.label) byLabel.set(c.label, c);
      }
    }
    // Each memory's strongest related link: the only one drawn when a big graph is zoomed out.
    const strongest = new Set<Link>();
    for (let i = 0; i < n; i++) {
      let best = -1;
      for (const li of byNode.get(i) ?? []) if (!links[li].saved && (best < 0 || links[li].strength > links[best].strength)) best = li;
      if (best >= 0) strongest.add(links[best]);
    }
    // Clicking a memory focuses on it and its neighbours; a second click opens it.
    let focus = -1;

    // Hundreds of memories: zoomed out, each topic is one bubble; click one to open it.
    const huge = n - agentIdx.length > 250;
    // The more memories, the smaller each dot, so the network keeps room to breathe.
    for (const p of nodes) if (p.kind === "memory" && busy) p.r = huge ? 1.4 + (p.r - 2.6) * 0.4 : 2 + (p.r - 2.6) * 0.6;
    const topicOf = new Int32Array(n).fill(-1);
    clusters.forEach((c, ci) => { for (const i of c.members) topicOf[i] = ci; });
    // The topic opened from the overview, and the one under the pointer.
    let topic = -1;
    let hotTopic = -1;
    // How many links run between each pair of topics: one line per pair in the overview.
    const between = new Map<string, number>();
    for (const l of links) {
      const a = topicOf[l.a];
      const b = topicOf[l.b];
      if (l.saved || a < 0 || b < 0 || a === b) continue;
      const key = a < b ? `${a}:${b}` : `${b}:${a}`;
      between.set(key, (between.get(key) ?? 0) + 1);
    }
    const bubble = (ci: number) => {
      const m = clusters[ci].members;
      let x = 0;
      let y = 0;
      for (const i of m) { x += nodes[i].x; y += nodes[i].y; }
      x /= m.length;
      y /= m.length;
      const ds = m.map((i) => Math.hypot(nodes[i].x - x, nodes[i].y - y)).sort((a, b) => a - b);
      return { x, y, r: ds[Math.floor(ds.length * 0.85)] + 14 };
    };
    let galaxy = false;
    // Half a topic name's width in layout units, so bubbles leave room for their names.
    const room = (ci: number) => ((clusters[ci].label || "TOPIC").length * 8.2 + 14) / 2 / Math.max(0.2, fitK);

    // ---------- Layout ----------
    let alpha = 1;
    const repel = (p: Sim, q: Sim, cut: number) => {
      let dx = q.x - p.x;
      let dy = q.y - p.y;
      let d2 = dx * dx + dy * dy;
      if (d2 < 0.01) { dx = Math.random() - 0.5; dy = Math.random() - 0.5; d2 = 0.5; }
      if (d2 > cut) return;
      const f = (2600 * alpha) / d2;
      const d = Math.sqrt(d2);
      p.vx -= (dx / d) * f; p.vy -= (dy / d) * f;
      q.vx += (dx / d) * f; q.vy += (dy / d) * f;
    };
    // Hundreds of memories: only near neighbours push each other (a grid of cells), so a frame
    // costs about n instead of n²; topics are kept apart by their own forces above.
    const CELL = 150;
    const grid = new Map<number, number[]>();
    const tick = () => {
      if (huge) {
        grid.clear();
        nodes.forEach((p, i) => {
          const key = (Math.floor(p.x / CELL) + 5000) * 10000 + Math.floor(p.y / CELL) + 5000;
          const cell = grid.get(key);
          if (cell) cell.push(i);
          else grid.set(key, [i]);
        });
        for (let i = 0; i < n; i++) {
          const p = nodes[i];
          const gx = Math.floor(p.x / CELL) + 5000;
          const gy = Math.floor(p.y / CELL) + 5000;
          for (let ox = -1; ox <= 1; ox++) for (let oy = -1; oy <= 1; oy++) {
            for (const j of grid.get((gx + ox) * 10000 + gy + oy) ?? []) if (j > i) repel(p, nodes[j], CELL * CELL);
          }
        }
      } else {
        for (let i = 0; i < n; i++) for (let j = i + 1; j < n; j++) repel(nodes[i], nodes[j], 360000);
      }
      for (const l of links) {
        const p = nodes[l.a];
        const q = nodes[l.b];
        const dx = q.x - p.x;
        const dy = q.y - p.y;
        const d = Math.sqrt(dx * dx + dy * dy) || 1;
        if (l.saved) {
          // An agent settles among the memories it saved; it doesn't drag them, so topics,
          // not agents, shape the network. In a big network agents keep to their ring instead.
          if (busy) continue;
          const f = ((d - 60) / d) * 0.03 * alpha;
          p.vx += dx * f; p.vy += dy * f;
          continue;
        }
        // Short, firm links pull a topic into its own cluster.
        const rest = (busy ? 42 : 80) - l.strength * (busy ? 14 : 26);
        const f = ((d - rest) / d) * (busy ? 0.09 : 0.06) * alpha;
        p.vx += dx * f; p.vy += dy * f;
        q.vx -= dx * f; q.vy -= dy * f;
      }
      // Members of a cluster drift to its centre, so topics sit apart from each other.
      if (busy) {
        for (const c of clusters) {
          let cx = 0;
          let cy = 0;
          for (const i of c.members) { cx += nodes[i].x; cy += nodes[i].y; }
          cx /= c.members.length;
          cy /= c.members.length;
          for (const i of c.members) { nodes[i].vx += (cx - nodes[i].x) * 0.03 * alpha; nodes[i].vy += (cy - nodes[i].y) * 0.03 * alpha; }
        }
        // Clusters push each other apart as wholes.
        const centres = clusters.map((c) => {
          let x = 0;
          let y = 0;
          for (const i of c.members) { x += nodes[i].x; y += nodes[i].y; }
          return { x: x / c.members.length, y: y / c.members.length, c };
        });
        for (let a = 0; a < centres.length; a++) for (let b = a + 1; b < centres.length; b++) {
          const dx = centres[b].x - centres[a].x;
          const dy = centres[b].y - centres[a].y;
          const d = Math.max(30, Math.hypot(dx, dy));
          const f = ((huge ? 16000 : 5000) * alpha) / (d * d);
          for (const i of centres[a].c.members) { nodes[i].vx -= (dx / d) * f; nodes[i].vy -= (dy / d) * f; }
          for (const i of centres[b].c.members) { nodes[i].vx += (dx / d) * f; nodes[i].vy += (dy / d) * f; }
        }
        // Hundreds of memories: topic bubbles never overlap; overlapping ones step apart.
        if (huge) {
          const bs = clusters.map((_, ci) => bubble(ci));
          for (let a = 0; a < bs.length; a++) for (let b = a + 1; b < bs.length; b++) {
            const dx = bs[b].x - bs[a].x;
            const dy = bs[b].y - bs[a].y;
            const d = Math.max(1, Math.hypot(dx, dy));
            const gap = Math.max(bs[a].r, room(a)) + Math.max(bs[b].r, room(b)) + 24 / fitK - d;
            if (gap <= 0) continue;
            const ux = (dx / d) * gap * 0.15;
            const uy = (dy / d) * gap * 0.15;
            for (const i of clusters[a].members) { nodes[i].x -= ux; nodes[i].y -= uy; }
            for (const i of clusters[b].members) { nodes[i].x += ux; nodes[i].y += uy; }
          }
        }
      }
      // In a big network, agents are stations on a ring around it, evenly spaced.
      if (busy && agentIdx.length) {
        let reach = 0;
        if (huge) clusters.forEach((_, ci) => { const b = bubble(ci); reach = Math.max(reach, Math.hypot(b.x, b.y) + Math.max(b.r, room(ci))); });
        else for (const p of nodes) if (p.kind === "memory") reach = Math.max(reach, Math.hypot(p.x, p.y));
        const ring = reach + (huge ? 50 : 70);
        agentIdx.forEach((i, k) => {
          const a = -Math.PI / 2 + (k / agentIdx.length) * Math.PI * 2;
          const p = nodes[i];
          p.vx += (Math.cos(a) * ring - p.x) * 0.08;
          p.vy += (Math.sin(a) * ring - p.y) * 0.08;
        });
      }
      for (const p of nodes) {
        p.vx -= p.x * 0.002 * alpha;
        p.vy -= p.y * 0.002 * alpha;
        if (p.pinned) { p.vx = 0; p.vy = 0; continue; }
        p.vx *= 0.6; p.vy *= 0.6;
        // A speed limit, so nodes that start on top of each other don't fly off.
        const v = Math.hypot(p.vx, p.vy);
        if (v > 24) { p.vx *= 24 / v; p.vy *= 24 / v; }
        p.x += p.vx; p.y += p.vy;
      }
      // Bigger networks cool more slowly, so their clusters have time to untangle.
      alpha *= busy ? 0.993 : 0.985;
    };

    // ---------- View ----------
    const view = { x: 0, y: 0, k: 1 };
    // The zoom the frame fits at; zooming in past it brings back every link.
    let fitK = 1;
    // Until you pan or zoom, the view keeps the whole network in frame.
    let follow = true;
    let placed = false;
    const fit = () => {
      if (!follow || !nodes.length) return;
      // The middle 96% of memories, so one straggler can't shrink the whole picture, and every
      // agent; or, with a topic open, just that topic.
      const mem = topic >= 0 ? clusters[topic].members.map((i) => nodes[i]) : nodes.filter((p) => p.kind === "memory");
      const xs = mem.map((p) => p.x).sort((a, b) => a - b);
      const ys = mem.map((p) => p.y).sort((a, b) => a - b);
      const cut = Math.floor(mem.length * 0.02);
      let [x0, x1, y0, y1] = mem.length ? [xs[cut], xs[xs.length - 1 - cut], ys[cut], ys[ys.length - 1 - cut]] : [0, 0, 0, 0];
      if (topic < 0) for (const p of nodes) if (p.kind === "agent") { x0 = Math.min(x0, p.x - 40); x1 = Math.max(x1, p.x + 40); y0 = Math.min(y0, p.y - 10); y1 = Math.max(y1, p.y + 30); }
      const k = Math.min(1.6, Math.min((w - 120) / Math.max(1, x1 - x0), (h - 120) / Math.max(1, y1 - y0)));
      if (topic < 0) fitK = k;
      // Glide to a new frame; the first one is placed at once.
      const ease = still || !placed ? 1 : 0.14;
      placed = true;
      view.k += (k - view.k) * ease;
      view.x += (-((x0 + x1) / 2) * k - view.x) * ease;
      view.y += (-((y0 + y1) / 2) * k - view.y) * ease;
    };
    // Wheel zoom: a target scale and the point under the cursor that stays put; each frame
    // closes part of the gap, so a scroll glides instead of jumping.
    const zoom = { k: 0, ax: 0, ay: 0 };
    const zoomStep = () => {
      if (!zoom.k) return;
      const k1 = still || Math.abs(zoom.k - view.k) < zoom.k * 0.002 ? zoom.k : view.k + (zoom.k - view.k) * 0.3;
      view.x = zoom.ax - ((zoom.ax - view.x) * k1) / view.k;
      view.y = zoom.ay - ((zoom.ay - view.y) * k1) / view.k;
      view.k = k1;
      if (k1 === zoom.k) zoom.k = 0;
    };
    const screen = (x: number, y: number) => ({ x: w / 2 + view.x + x * view.k, y: h / 2 + view.y + y * view.k });

    /** The curve of a link: its ends and the control point it bows through. */
    const curve = (l: Link) => {
      const p = nodes[l.a];
      const q = nodes[l.b];
      const dx = q.x - p.x;
      const dy = q.y - p.y;
      const bend = l.saved ? 0.08 : busy ? 0.07 : 0.16;
      return { p, q, cx: (p.x + q.x) / 2 - dy * bend * l.bow, cy: (p.y + q.y) / 2 + dx * bend * l.bow };
    };
    const along = (l: Link, t: number) => {
      const { p, q, cx, cy } = curve(l);
      const u = 1 - t;
      return { x: u * u * p.x + 2 * u * t * cx + t * t * q.x, y: u * u * p.y + 2 * u * t * cy + t * t * q.y };
    };

    // ---------- Signals ----------
    const pulses: Pulse[] = [];
    const ripples: Ripple[] = [];
    const fire = (link: number, from: number) => {
      if (pulses.length < 60) pulses.push({ link, t: 0, from, speed: 0.008 + Math.random() * 0.01 });
    };
    let lastFire = 0;

    // ---------- Drawing ----------
    let hot = -1;
    let time = 0;
    // Theme colours, re-read once a second so a theme switch shows without a style recalc each frame.
    let colours = { accent: "", text: "", muted: "", bg: "", at: -Infinity };
    const draw = () => {
      const now = performance.now();
      if (now - colours.at > 1000) colours = { accent: css("--accent-hi", "#8b7bff"), text: css("--text", "#e8e8e8"), muted: css("--text-3", "#777"), bg: css("--card", "#111"), at: now };
      const { accent, text, muted, bg } = colours;
      zoomStep();
      fit();
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, w, h);

      // A faint dot grid that moves with the view.
      const step = 26 * view.k;
      if (step > 9) {
        ctx.fillStyle = withAlpha(muted, 0.16);
        const ox = (((w / 2 + view.x) % step) + step) % step;
        const oy = (((h / 2 + view.y) % step) + step) % step;
        for (let x = ox; x < w; x += step) for (let y = oy; y < h; y += step) ctx.fillRect(x, y, 1, 1);
      }

      ctx.save();
      ctx.translate(w / 2 + view.x, h / 2 + view.y);
      ctx.scale(view.k, view.k);
      const px = 1 / view.k;
      const centre = focus >= 0 ? focus : hot;
      const near = centre >= 0 ? new Set((byNode.get(centre) ?? []).flatMap((i) => [links[i].a, links[i].b]).concat(centre)) : null;
      // Zoomed out on a big graph: one link per memory, halos only where memories get used.
      const overview = busy && centre < 0 && topic < 0 && view.k < fitK * 1.4;
      // Hundreds of memories, zoomed out: topics as bubbles, memories as dust.
      // Topics fade into memories as you zoom in, rather than switching at one zoom.
      const fade = huge && focus < 0 && topic < 0 ? Math.max(0, Math.min(1, (fitK * 2.6 - view.k) / (fitK * 1.0))) : 0;
      galaxy = fade > 0.5;
      // What's on screen, in layout units, so off-screen links and memories aren't drawn.
      const vx0 = (-w / 2 - view.x) / view.k - 20;
      const vx1 = (w / 2 - view.x) / view.k + 20;
      const vy0 = (-h / 2 - view.y) / view.k - 20;
      const vy1 = (h / 2 - view.y) / view.k + 20;
      const seen = (p: Sim) => p.x > vx0 && p.x < vx1 && p.y > vy0 && p.y < vy1;
      const inTopic = (i: number) => topic < 0 || topicOf[i] === topic || nodes[i].kind === "agent";
      const lit = (i: number) => (!near || near.has(i)) && inTopic(i);

      if (fade > 0) {
        ctx.globalAlpha = fade;
        const bs = clusters.map((_, ci) => bubble(ci));
        for (const [key, count] of between) {
          const [a, b] = key.split(":").map(Number);
          const on = hotTopic < 0 || hotTopic === a || hotTopic === b;
          ctx.beginPath();
          ctx.moveTo(bs[a].x, bs[a].y);
          ctx.lineTo(bs[b].x, bs[b].y);
          ctx.strokeStyle = withAlpha(accent, on ? Math.min(0.5, 0.1 + count * 0.05) : 0.05);
          ctx.lineWidth = Math.min(4, 0.6 + count * 0.35) * px;
          ctx.stroke();
        }
        ctx.fillStyle = withAlpha(accent, 0.4);
        for (const p of nodes) if (p.kind === "memory") ctx.fillRect(p.x - 0.9 * px, p.y - 0.9 * px, 1.8 * px, 1.8 * px);
        bs.forEach((b, ci) => {
          const on = ci === hotTopic;
          ctx.beginPath();
          ctx.arc(b.x, b.y, b.r, 0, Math.PI * 2);
          ctx.fillStyle = withAlpha(accent, on ? 0.12 : 0.05);
          ctx.fill();
          ctx.strokeStyle = withAlpha(accent, on ? 0.9 : 0.4);
          ctx.lineWidth = (on ? 1.4 : 1) * px;
          ctx.stroke();
        });
        // Names on top of everything, with a backing so dust never runs through them.
        ctx.textAlign = "center";
        ctx.lineJoin = "round";
        bs.forEach((b, ci) => {
          const c = clusters[ci];
          ctx.font = `600 ${11 * px}px ui-monospace, SFMono-Regular, monospace`;
          ctx.strokeStyle = bg;
          ctx.lineWidth = 4 * px;
          const name = c.label || "TOPIC";
          ctx.letterSpacing = `${1.5 * px}px`;
          ctx.strokeText(name, b.x, b.y);
          ctx.fillStyle = text;
          ctx.fillText(name, b.x, b.y);
          ctx.font = `${9.5 * px}px ui-monospace, SFMono-Regular, monospace`;
          ctx.strokeText(`${c.members.length}`, b.x, b.y + 14 * px);
          ctx.fillStyle = muted;
          ctx.fillText(`${c.members.length}`, b.x, b.y + 14 * px);
          ctx.letterSpacing = "0px";
        });
        ctx.globalAlpha = 1;
      }
      const detail = 1 - fade;

      // Links: curved, brighter for stronger ones and around what you hover.
      ctx.globalAlpha = detail;
      for (const l of detail > 0 ? links : []) {
        if (!seen(nodes[l.a]) && !seen(nodes[l.b])) continue;
        const { p, q, cx, cy } = curve(l);
        const on = !near || l.a === centre || l.b === centre;
        if (topic >= 0 && !l.saved && !(inTopic(l.a) && inTopic(l.b))) continue;
        if (l.saved && busy && !(centre >= 0 && (l.a === centre || l.b === centre))) continue;
        if (overview && !l.saved && !strongest.has(l)) continue;
        ctx.beginPath();
        ctx.moveTo(p.x, p.y);
        ctx.quadraticCurveTo(cx, cy, q.x, q.y);
        if (l.saved) {
          ctx.setLineDash([2 * px, 4 * px]);
          ctx.strokeStyle = withAlpha(muted, on ? 0.45 : 0.08);
          ctx.lineWidth = 0.8 * px;
        } else {
          ctx.setLineDash([]);
          ctx.strokeStyle = withAlpha(accent, on ? (near ? 0.85 : (0.14 + l.strength * 0.42) * density) : 0.04);
          ctx.lineWidth = (busy ? 0.6 + l.strength : 0.8 + l.strength * 1.4) * px;
        }
        ctx.stroke();
      }
      ctx.setLineDash([]);

      // Signals travelling along links, with a short fading trail; only their heads glow.
      ctx.globalAlpha = 1;
      for (const s of fade > 0 ? [] : pulses) {
        const l = links[s.link];
        const forward = s.from === l.a;
        for (let k = 0; k < 5; k++) {
          const t = s.t - k * 0.035;
          if (t < 0 || t > 1) continue;
          const pt = along(l, forward ? t : 1 - t);
          ctx.beginPath();
          ctx.arc(pt.x, pt.y, (k === 0 ? 2.2 : 1.6 - k * 0.25) * px, 0, Math.PI * 2);
          ctx.fillStyle = withAlpha(k === 0 ? text : accent, k === 0 ? 0.95 : 0.6 - k * 0.12);
          if (k === 0) {
            ctx.shadowColor = accent;
            ctx.shadowBlur = 10;
          }
          ctx.fill();
          ctx.shadowBlur = 0;
        }
      }

      // Ripples from a click.
      for (const r of ripples) {
        ctx.beginPath();
        ctx.arc(r.x, r.y, (6 + r.t * 46) * px, 0, Math.PI * 2);
        ctx.strokeStyle = withAlpha(accent, 0.7 * (1 - r.t));
        ctx.lineWidth = 1.2 * px;
        ctx.stroke();
      }

      // Nodes.
      nodes.forEach((p, i) => {
        const r = p.r * px;
        if (p.kind === "memory" && (detail <= 0 || !seen(p))) return;
        ctx.globalAlpha = (lit(i) ? 1 : topic >= 0 && !inTopic(i) ? 0.08 : 0.15) * (p.kind === "memory" ? detail : 1);
        if (p.kind === "agent") {
          // A hexagon station with a lit core.
          ctx.beginPath();
          for (let k = 0; k < 6; k++) {
            const a = Math.PI / 6 + (k * Math.PI) / 3;
            const hx = p.x + Math.cos(a) * r * 1.25;
            const hy = p.y + Math.sin(a) * r * 1.25;
            if (k) ctx.lineTo(hx, hy);
            else ctx.moveTo(hx, hy);
          }
          ctx.closePath();
          ctx.fillStyle = bg;
          ctx.fill();
          ctx.strokeStyle = text;
          ctx.lineWidth = 1.3 * px;
          ctx.stroke();
          ctx.beginPath();
          ctx.arc(p.x, p.y, 1.8 * px, 0, Math.PI * 2);
          ctx.fillStyle = text;
          ctx.fill();
          ctx.font = `600 ${9.5 * px}px ui-monospace, SFMono-Regular, monospace`;
          ctx.textAlign = "center";
          ctx.fillStyle = muted;
          ctx.fillText(p.label.toUpperCase().split("").join(" "), p.x, p.y + r * 1.25 + 14 * px);
        } else {
          // A breathing halo: wider and brighter the more the memory is recalled.
          const breath = still ? 0.5 : (Math.sin(time * 1.6 + p.phase) + 1) / 2;
          const used = Math.min(5, p.recalled);
          if (!(overview && used < 2) && !(huge && topic < 0)) {
          ctx.beginPath();
          ctx.arc(p.x, p.y, r + (3 + used * 0.9 + breath * 2.5) * px, 0, Math.PI * 2);
          ctx.strokeStyle = withAlpha(accent, (0.12 + used * 0.05) * (0.6 + breath * 0.4));
          ctx.lineWidth = px;
          ctx.stroke();
          }
          ctx.beginPath();
          ctx.arc(p.x, p.y, r, 0, Math.PI * 2);
          if (p.shared) {
            ctx.fillStyle = i === hot ? text : accent;
            ctx.fill();
          } else {
            ctx.fillStyle = bg;
            ctx.fill();
            ctx.setLineDash([1.6 * px, 1.6 * px]);
            ctx.strokeStyle = accent;
            ctx.lineWidth = 1.4 * px;
            ctx.stroke();
            ctx.setLineDash([]);
          }
        }
      });
      ctx.globalAlpha = 1;

      // Cluster labels, above each topic, when nothing is in focus.
      if (busy && centre < 0 && !galaxy && topic < 0) {
        ctx.font = `600 ${10 * px}px ui-monospace, SFMono-Regular, monospace`;
        ctx.textAlign = "center";
        for (const c of clusters) {
          if (!c.label) continue;
          let x = 0;
          let top = Infinity;
          for (const i of c.members) { x += nodes[i].x; top = Math.min(top, nodes[i].y); }
          ctx.fillStyle = withAlpha(muted, 0.95);
          ctx.fillText(c.label.split("").join(" "), x / c.members.length, top - 16 * px);
        }
      }
      ctx.restore();

      // With a topic open: which one, and the way back.
      if (topic >= 0) {
        ctx.font = "600 10px ui-monospace, SFMono-Regular, monospace";
        ctx.textAlign = "left";
        ctx.fillStyle = text;
        ctx.fillText(`TOPIC · ${(clusters[topic].label || "TOPIC").split("").join(" ")} · ${clusters[topic].members.length}`, 30, 34);
        ctx.fillStyle = muted;
        ctx.fillText("ESC OR CLICK EMPTY SPACE TO GO BACK", 30, 50);
      }

      // The frame: corner brackets.
      ctx.strokeStyle = withAlpha(muted, 0.55);
      ctx.lineWidth = 1;
      const c = 14;
      const m = 10;
      for (const [x, y, sx, sy] of [[m, m, 1, 1], [w - m, m, -1, 1], [m, h - m, 1, -1], [w - m, h - m, -1, -1]] as const) {
        ctx.beginPath();
        ctx.moveTo(x, y + sy * c);
        ctx.lineTo(x, y);
        ctx.lineTo(x + sx * c, y);
        ctx.stroke();
      }
    };

    const centre0 = () => (focus >= 0 ? focus : hot);

    // ---------- Loop ----------
    let frame = 0;
    let prev = performance.now();
    const loop = (now: number) => {
      const dt = Math.min(0.05, (now - prev) / 1000);
      prev = now;
      time += dt;
      if (alpha > 0.02) tick();
      // A signal now and then along a random link; stronger links fire more often.
      if (related.length && !galaxy && centre0() < 0 && now - lastFire > (busy ? 900 : 420)) {
        lastFire = now;
        const li = related[Math.floor(Math.random() * related.length)];
        if (Math.random() < 0.4 + links[li].strength) fire(li, Math.random() < 0.5 ? links[li].a : links[li].b);
      }
      for (const s of pulses) s.t += s.speed * (dt * 60);
      for (let i = pulses.length - 1; i >= 0; i--) if (pulses[i].t > 1.18) pulses.splice(i, 1);
      for (const r of ripples) r.t += dt * 1.6;
      for (let i = ripples.length - 1; i >= 0; i--) if (ripples[i].t >= 1) ripples.splice(i, 1);
      draw();
      frame = requestAnimationFrame(loop);
    };
    // Settle before the first frame (within a quarter second), so the network appears already
    // arranged; what moves after that is the signals.
    const settleBy = performance.now() + 250;
    for (let t = 0; alpha > (still ? 0.02 : 0.05) && performance.now() < settleBy; t++) {
      tick();
      if (huge && t % 25 === 0) { placed = false; fit(); }
    }
    placed = false;
    if (still) {
      while (alpha > 0.02) tick();
      draw();
    } else {
      frame = requestAnimationFrame(loop);
    }
    const wake = () => {
      alpha = Math.max(alpha, 0.3);
      if (still) {
        while (alpha > 0.02) tick();
        draw();
      }
    };

    // ---------- Pointer ----------
    const toWorld = (e: PointerEvent) => {
      const r = el.getBoundingClientRect();
      return { x: (e.clientX - r.left - w / 2 - view.x) / view.k, y: (e.clientY - r.top - h / 2 - view.y) / view.k };
    };
    const pick = (x: number, y: number) => {
      let best = -1;
      let bd = Infinity;
      nodes.forEach((p, i) => {
        // In the overview only agents and topics take clicks; in an open topic, only its own.
        if ((galaxy && p.kind === "memory") || !inTopicNow(i)) return;
        const d = Math.hypot(p.x - x, p.y - y);
        if (d < (p.r + 7) / view.k && d < bd) {
          bd = d;
          best = i;
        }
      });
      return best;
    };
    const inTopicNow = (i: number) => topic < 0 || topicOf[i] === topic || nodes[i].kind === "agent";
    const pickTopic = (x: number, y: number) => {
      let best = -1;
      let bd = Infinity;
      clusters.forEach((_, ci) => {
        const b = bubble(ci);
        const d = Math.hypot(b.x - x, b.y - y);
        if (d < b.r && d / b.r < bd) { bd = d / b.r; best = ci; }
      });
      return best;
    };
    let drag: { node: number; topic: number; ox: number; oy: number; moved: boolean } | null = null;
    const down = (e: PointerEvent) => {
      const p = toWorld(e);
      const i = pick(p.x, p.y);
      drag = { node: i, topic: galaxy && i < 0 ? pickTopic(p.x, p.y) : -1, ox: e.clientX, oy: e.clientY, moved: false };
      if (i >= 0) nodes[i].pinned = true;
      el.setPointerCapture(e.pointerId);
    };
    const move = (e: PointerEvent) => {
      const p = toWorld(e);
      if (drag) {
        if (Math.abs(e.clientX - drag.ox) + Math.abs(e.clientY - drag.oy) > 3) drag.moved = true;
        if (drag.node >= 0) {
          nodes[drag.node].x = p.x;
          nodes[drag.node].y = p.y;
          wake();
        } else {
          follow = false;
          view.x += e.movementX;
          view.y += e.movementY;
        }
        if (still) draw();
        return;
      }
      const i = pick(p.x, p.y);
      const t = galaxy && i < 0 ? pickTopic(p.x, p.y) : -1;
      if (t !== hotTopic) {
        hotTopic = t;
        if (still) draw();
      }
      if (t >= 0) {
        const s = screen(p.x, p.y);
        const out = [...between].filter(([k]) => k.split(":").map(Number).includes(t)).reduce((sum, [, c]) => sum + c, 0);
        el.style.cursor = "pointer";
        setHover({ label: `${clusters[t].members.length} memories. Click to open.`, kind: "topic", title: clusters[t].label, shared: true, recalled: 0, links: out, x: s.x, y: s.y });
        return;
      }
      if (i !== hot) {
        hot = i;
        // A burst of signals out of the memory you point at.
        if (i >= 0 && !still) for (const li of byNode.get(i) ?? []) if (!links[li].saved) fire(li, i);
        if (still) draw();
      }
      el.style.cursor = i >= 0 ? "pointer" : "grab";
      if (i >= 0) {
        const q = nodes[i];
        const s = screen(q.x, q.y);
        const count = (byNode.get(i) ?? []).filter((li) => !links[li].saved).length;
        setHover({ label: q.label, kind: q.kind, shared: q.shared, recalled: q.recalled, links: count, x: s.x, y: s.y });
      } else setHover(null);
    };
    const up = () => {
      if (drag && drag.node >= 0) {
        const q = nodes[drag.node];
        q.pinned = false;
        if (!drag.moved && q.kind === "memory") {
          ripples.push({ x: q.x, y: q.y, t: 0 });
          if (focus === drag.node || !busy) setTimeout(() => onOpen(q.id), still ? 0 : 280);
          else {
            focus = drag.node;
            if (!still) for (const li of byNode.get(focus) ?? []) if (!links[li].saved) fire(li, focus);
          }
        } else if (!drag.moved && q.kind === "agent") {
          focus = focus === drag.node ? -1 : drag.node;
        }
      } else if (drag && !drag.moved && drag.topic >= 0) {
        // Open a topic: glide in on its memories.
        topic = drag.topic;
        hotTopic = -1;
        follow = true;
        zoom.k = 0;
        setHover(null);
      } else if (drag && !drag.moved) {
        if (focus >= 0) focus = -1;
        else if (topic >= 0) { topic = -1; follow = true; zoom.k = 0; }
      }
      drag = null;
      if (still) draw();
    };
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      follow = false;
      const r = el.getBoundingClientRect();
      zoom.ax = e.clientX - r.left - w / 2;
      zoom.ay = e.clientY - r.top - h / 2;
      // Lines (Firefox) and pages scroll in bigger units than pixels.
      const dy = e.deltaY * (e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? h : 1);
      zoom.k = Math.max(fitK * 0.5, Math.min(4, (zoom.k || view.k) * Math.exp(-Math.max(-120, Math.min(120, dy)) * 0.0022)));
      if (still) draw();
    };
    const esc = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (focus >= 0) focus = -1;
      else if (topic >= 0) { topic = -1; follow = true; zoom.k = 0; }
      else return;
      if (still) draw();
    };
    window.addEventListener("keydown", esc);
    const leave = () => {
      hot = -1;
      hotTopic = -1;
      setHover(null);
      if (still) draw();
    };
    el.addEventListener("pointerdown", down);
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerup", up);
    el.addEventListener("pointerleave", leave);
    el.addEventListener("wheel", wheel, { passive: false });
    const ro = new ResizeObserver(() => {
      size();
      draw();
    });
    ro.observe(box);
    return () => {
      cancelAnimationFrame(frame);
      ro.disconnect();
      el.removeEventListener("pointerdown", down);
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerup", up);
      el.removeEventListener("pointerleave", leave);
      el.removeEventListener("wheel", wheel);
      window.removeEventListener("keydown", esc);
    };
  }, [graph]);

  const memories = graph.nodes.filter((n) => n.kind === "memory").length;
  const agents = graph.nodes.length - memories;
  const linkCount = graph.edges.filter((e) => e.kind === "related").length;
  return (
    <div className="mem-graph card flush">
      <div className="mem-graph-hud">
        <span><i className="dot shared" />SHARED</span>
        <span><i className="dot private" />PRIVATE</span>
        <span><i className="hex" />AGENT</span>
        <span className="spacer" />
        <span>NODES <b>{memories}</b></span>
        <span>LINKS <b>{linkCount}</b></span>
        <span>AGENTS <b>{agents}</b></span>
      </div>
      <div ref={wrap} className="mem-graph-canvas">
        <canvas ref={canvas} aria-label={`A network of ${memories} memories and how they connect`} role="img" />
        {hover && (
          <div className="mem-graph-tip" style={{ left: Math.max(8, Math.min(hover.x + 16, (wrap.current?.clientWidth ?? 800) - 300)), top: hover.y + 14 }}>
            <div className="mem-graph-tip-head">
              {hover.kind === "topic"
                ? `TOPIC · ${hover.title || "UNNAMED"} · ${hover.links} LINK${hover.links === 1 ? "" : "S"} TO OTHER TOPICS`
                : hover.kind === "agent"
                ? "AGENT"
                : `MEMORY · ${hover.shared ? "SHARED" : "PRIVATE"} · RECALLED ${hover.recalled}× · ${hover.links} LINK${hover.links === 1 ? "" : "S"}`}
            </div>
            <div className="mem-graph-tip-body">{hover.label}</div>
          </div>
        )}
        <div className="mem-graph-hint">DRAG · SCROLL TO ZOOM · CLICK TO OPEN</div>
      </div>
    </div>
  );
}
