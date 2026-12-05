import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Pause, Play } from "lucide-react";
import { api, isLive, onMetricsTick } from "../backend";
import type { MetricsRange } from "../bindings/MetricsRange";
import { useStore } from "../store";
import { LineChart } from "../components/LineChart";

type Range = "15m" | "1h" | "24h";
const POINTS = 40;
const MINUTES: Record<Range, number> = { "15m": 15, "1h": 60, "24h": 1440 };

interface Metric {
  key: string;
  label: string;
  /** Counters are zero when nothing happened; gauges are unknown without a sample. */
  counter: boolean;
  format: (v: number) => string;
  /** For the sample data in the browser preview. */
  base: number;
  jitter: number;
}

const k = (v: number) => (v >= 1000 ? `${(v / 1000).toFixed(v >= 10000 ? 0 : 1)}k` : v.toFixed(0));

const METRICS: Metric[] = [
  { key: "requests", label: "Model requests per minute", counter: true, format: (v) => v.toFixed(0), base: 42, jitter: 0.35 },
  { key: "tokens", label: "Tokens per minute", counter: true, format: k, base: 61000, jitter: 0.3 },
  { key: "latency_p95", label: "p95 latency", counter: false, format: (v) => `${(v / 1000).toFixed(1)}s`, base: 1850, jitter: 0.25 },
  { key: "error_pct", label: "Error rate", counter: false, format: (v) => `${v.toFixed(1)}%`, base: 1.6, jitter: 0.6 },
  { key: "cpu_pct", label: "Sandbox CPU", counter: false, format: (v) => `${v.toFixed(0)}%`, base: 35, jitter: 0.4 },
  { key: "mem_mb", label: "Sandbox memory", counter: false, format: (v) => (v >= 1024 ? `${(v / 1024).toFixed(1)} GB` : `${v.toFixed(0)} MB`), base: 900, jitter: 0.15 },
  { key: "agents_running", label: "Agents working", counter: false, format: (v) => v.toFixed(0), base: 3, jitter: 0.5 },
];

// Sample data for the browser preview: a bounded random walk per metric.
function walk(seed: number, base: number, jitter: number, n: number) {
  let s = seed;
  const rand = () => ((s = (s * 9301 + 49297) % 233280) / 233280);
  const out: number[] = [];
  let v = base;
  for (let i = 0; i < n; i++) {
    v = Math.max(base * 0.25, Math.min(base * 1.9, v + (rand() - 0.5) * base * jitter));
    out.push(v);
  }
  return out;
}

const clockAt = (unixMinute: number) => new Date(unixMinute * 60000).toTimeString().slice(0, 5);

/** A series with its gaps filled for the chart: counters as zero, gauges carried forward. */
function fill(points: (number | null)[], counter: boolean): number[] {
  let last = 0;
  return points.map((p) => {
    if (p === null) return counter ? 0 : last;
    last = p;
    return p;
  });
}

export function MonitoringPanel() {
  const { state } = useStore();
  const ns = state.ns;
  const live = isLive();
  const [range, setRange] = useState<Range>("1h");
  const [following, setFollowing] = useState(true);
  const [data, setData] = useState<MetricsRange | null>(null);

  // The desktop app: real buckets from the core, refreshed on each tick while following.
  const load = useCallback(() => {
    if (!live) return;
    api.metricsQuery(ns, METRICS.map((m) => m.key), MINUTES[range], POINTS).then(setData).catch(() => {});
  }, [ns, range, live]);
  useEffect(load, [load]);
  const busy = useRef(false);
  useEffect(() => {
    if (!live || !following) return;
    const off = onMetricsTick((t) => {
      if (t.ns !== ns || busy.current) return;
      busy.current = true;
      api.metricsQuery(ns, METRICS.map((m) => m.key), MINUTES[range], POINTS).then(setData).catch(() => {}).finally(() => { busy.current = false; });
    });
    return () => { void off.then((f) => f()); };
  }, [ns, range, live, following]);

  // The browser preview: sample curves that drift while following.
  const seed = ns.length * 97 + range.length * 13;
  const [sample, setSample] = useState(() => Object.fromEntries(METRICS.map((m, i) => [m.key, walk(seed + i * 31, m.base, m.jitter, POINTS)])));
  useEffect(() => { if (!live) setSample(Object.fromEntries(METRICS.map((m, i) => [m.key, walk(seed + i * 31, m.base, m.jitter, POINTS)]))); }, [seed, live]);
  useEffect(() => {
    if (live || !following) return;
    const t = setInterval(() => {
      setSample((prev) => Object.fromEntries(METRICS.map((m) => {
        const arr = prev[m.key];
        const next = Math.max(m.base * 0.25, Math.min(m.base * 1.9, arr[arr.length - 1] + (Math.random() - 0.5) * m.base * m.jitter));
        return [m.key, [...arr.slice(1), next]];
      })));
    }, 2000);
    return () => clearInterval(t);
  }, [live, following]);

  const series = useMemo(() => {
    if (!live) return Object.fromEntries(METRICS.map((m) => [m.key, { values: sample[m.key], known: true }]));
    return Object.fromEntries(METRICS.map((m) => {
      const pts = data?.series.find((s) => s.key === m.key)?.points ?? [];
      return [m.key, { values: fill(pts, m.counter), known: pts.some((p) => p !== null) }];
    }));
  }, [live, data, sample]);

  const labels = useMemo(() => {
    if (live && data) return Array.from({ length: data.series[0]?.points.length ?? 0 }, (_, i) => clockAt(data.start + i * data.step));
    const step = MINUTES[range] / POINTS;
    const now = Date.now() / 60000;
    return Array.from({ length: POINTS }, (_, i) => clockAt(Math.floor(now - (POINTS - 1 - i) * step)));
  }, [live, data, range]);

  return (
    <section>
      <div className="row" style={{ margin: "0 0 12px" }}>
        <h2 style={{ fontSize: 15 }}>Monitoring</h2>
        <span className="spacer" />
        <div className="segmented">
          {(["15m", "1h", "24h"] as Range[]).map((r) => (
            <button key={r} className={range === r ? "active" : ""} onClick={() => setRange(r)}>{r}</button>
          ))}
        </div>
        <button className="btn sm" onClick={() => setFollowing(!following)} title={following ? "Pause live updates" : "Resume live updates"}>
          {following ? <Pause size={12} /> : <Play size={12} />} {following ? "Live" : "Paused"}
        </button>
      </div>

      <div className="metric-grid">
        {METRICS.map((m) => {
          const s = series[m.key];
          const now = s.values[s.values.length - 1] ?? 0;
          return (
            <div key={m.key} className="card">
              <div className="card-head"><span className="card-title">{m.label}</span><span className="spacer" /><span className="mono">{s.known ? m.format(now) : "–"}</span></div>
              {s.values.length > 0 ? (
                <LineChart values={s.values} labels={labels} format={m.format} height={96} />
              ) : (
                <p className="faint small" style={{ margin: "28px 0" }}>Loading…</p>
              )}
              {live && !s.known && data && <p className="faint small" style={{ margin: "4px 0 0" }}>{m.key.startsWith("cpu") || m.key.startsWith("mem") ? "Shows once a sandbox is running." : "Nothing yet in this range."}</p>}
            </div>
          );
        })}
      </div>
    </section>
  );
}
