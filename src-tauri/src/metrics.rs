//! Monitoring (#21): a local time-series store of per-minute buckets, read by Pulse.
//!
//! Where the numbers come from:
//! - **Gateway** (`usage_events`): requests, errors, tokens, cost and latency per minute,
//!   rolled up from what the gateway metered. Rolling up is idempotent, so the current minute
//!   is simply rolled up again on every tick.
//! - **Agents** (`agent_runs`): runs started and crashed per minute.
//! - **Samples** (taken by `events::spawn_metrics` every 15 s): agents running and failed
//!   (the supervisor's view), sandboxes running, and CPU and memory summed over the running
//!   sandboxes from the engine's stats. A gauge bucket holds the minute's last sample.
//!
//! Buckets are kept 30 days (`store::data::prune`). The UI reads ranges with
//! `metrics_query` and follows the current minute through `metrics://tick` every 2 s.

use std::collections::{BTreeMap, HashMap};

use serde::Serialize;
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::store::Db;

pub const RETENTION_DAYS: i64 = 30;

/// Sums per bucket; a minute with no row is a minute with none.
const COUNTERS: &[&str] = &["requests", "errors", "tokens", "cost_micros", "runs", "crashes"];
/// Gauges: the average of the samples in a bucket; no sample means unknown.
const GAUGES: &[&str] = &["agents_running", "agents_failed", "sandboxes_running", "cpu_pct", "mem_mb", "latency_avg"];
/// The worst minute's 95th percentile in a bucket.
const PEAKS: &[&str] = &["latency_p95"];
/// Computed from two counters: errors as a share of requests.
const DERIVED: &[&str] = &["error_pct"];

pub fn now_minute() -> i64 {
    chrono::Utc::now().timestamp().div_euclid(60)
}

fn known(key: &str) -> bool {
    COUNTERS.contains(&key) || GAUGES.contains(&key) || PEAKS.contains(&key) || DERIVED.contains(&key)
}

fn upsert(c: &rusqlite::Connection, ns: &str, key: &str, minute: i64, value: f64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO metrics (ns, key, minute, value) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (ns, key, minute) DO UPDATE SET value = excluded.value",
        rusqlite::params![ns, key, minute, value],
    )?;
    Ok(())
}

/// Nearest-rank percentile of sorted values.
fn percentile(sorted: &[i64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1] as f64
}

const MINUTE_OF: &str = "CAST(strftime('%s', {col}) AS INTEGER) / 60";

fn minute_of(col: &str) -> String {
    MINUTE_OF.replace("{col}", col)
}

/// Roll gateway usage and agent runs from minute `from` to `to` (inclusive) into buckets.
/// Safe to repeat: every bucket in the range is rewritten from the source rows.
pub fn rollup(db: &Db, from: i64, to: i64) -> Result<usize> {
    if to < from {
        return Ok(0);
    }
    let (start, end) = (from * 60, (to + 1) * 60);
    db.with(|c| {
        let tx = c.unchecked_transaction()?;
        // Gateway: requests, errors, tokens, cost and latency.
        type Row = (String, i64, i64, i64, i64, i64);
        let rows: Vec<Row> = {
            let mut st = tx.prepare(&format!(
                "SELECT ns, {m}, status, input_tokens + output_tokens + cache_write + cache_read, cost_micros, latency_ms
                 FROM usage_events
                 WHERE ts >= datetime(?1, 'unixepoch') AND ts < datetime(?2, 'unixepoch')",
                m = minute_of("ts")
            ))?;
            let it = st.query_map([start, end], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?;
            it.collect::<rusqlite::Result<_>>()?
        };
        #[derive(Default)]
        struct Acc {
            requests: i64,
            errors: i64,
            tokens: i64,
            cost: i64,
            latencies: Vec<i64>,
        }
        let mut buckets: BTreeMap<(String, i64), Acc> = BTreeMap::new();
        for (ns, minute, status, tokens, cost, latency) in rows {
            let a = buckets.entry((ns, minute)).or_default();
            a.requests += 1;
            a.errors += i64::from(status >= 400);
            a.tokens += tokens;
            a.cost += cost;
            a.latencies.push(latency);
        }
        let mut written = 0;
        for ((ns, minute), mut a) in buckets {
            a.latencies.sort_unstable();
            let avg = a.latencies.iter().sum::<i64>() as f64 / a.latencies.len() as f64;
            for (key, value) in [
                ("requests", a.requests as f64),
                ("errors", a.errors as f64),
                ("tokens", a.tokens as f64),
                ("cost_micros", a.cost as f64),
                ("latency_avg", avg),
                ("latency_p95", percentile(&a.latencies, 95.0)),
            ] {
                upsert(&tx, &ns, key, minute, value)?;
                written += 1;
            }
        }
        // Agents: runs started and runs that crashed, by the minute they did.
        for (key, sql) in [
            ("runs", format!("SELECT ns, {m}, count(*) FROM agent_runs WHERE started_at >= datetime(?1, 'unixepoch') AND started_at < datetime(?2, 'unixepoch') GROUP BY 1, 2", m = minute_of("started_at"))),
            ("crashes", format!("SELECT ns, {m}, count(*) FROM agent_runs WHERE outcome = 'crashed' AND ended_at >= datetime(?1, 'unixepoch') AND ended_at < datetime(?2, 'unixepoch') GROUP BY 1, 2", m = minute_of("ended_at"))),
        ] {
            let rows: Vec<(String, i64, i64)> = {
                let mut st = tx.prepare(&sql)?;
                let it = st.query_map([start, end], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                it.collect::<rusqlite::Result<_>>()?
            };
            for (ns, minute, n) in rows {
                // A run of an agent whose namespace is gone has nowhere to go.
                if tx.query_row("SELECT 1 FROM namespaces WHERE id = ?1", [&ns], |_| Ok(())).is_ok() {
                    upsert(&tx, &ns, key, minute, n as f64)?;
                    written += 1;
                }
            }
        }
        tx.commit()?;
        Ok(written)
    })
}

/// Catch up after a start: roll up every minute since the last bucket the gateway wrote,
/// or the whole retention period on a fresh store.
pub fn backfill(db: &Db) -> Result<usize> {
    let now = now_minute();
    let last: Option<i64> = db.with(|c| Ok(c.query_row("SELECT max(minute) FROM metrics WHERE key = 'requests'", [], |r| r.get(0))?))?;
    let from = last.unwrap_or(now - RETENTION_DAYS * 1440).max(now - RETENTION_DAYS * 1440);
    rollup(db, from, now)
}

/// Write gauge samples for one namespace's current minute.
pub fn record(db: &Db, ns: &str, minute: i64, values: &[(&str, f64)]) -> Result<()> {
    db.with(|c| {
        for (key, value) in values {
            upsert(c, ns, key, minute, *value)?;
        }
        Ok(())
    })
}

/// A namespace's gauge samples: (namespace, [(key, value); 3]).
pub type Samples = (String, [(&'static str, f64); 3]);

/// What the supervisor and the store know right now, per namespace: agents running and
/// failed, sandboxes running. Every namespace gets a row, zeros included.
pub fn states(db: &Db) -> Result<Vec<Samples>> {
    db.with(|c| {
        let mut st = c.prepare(
            "SELECT n.id,
               (SELECT count(*) FROM agents a WHERE a.ns = n.id AND a.status = 'running'),
               (SELECT count(*) FROM agents a WHERE a.ns = n.id AND a.status IN ('failed', 'error')),
               (SELECT count(*) FROM sandboxes s WHERE s.ns = n.id AND s.status = 'running')
             FROM namespaces n",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                [
                    ("agents_running", r.get::<_, i64>(1)? as f64),
                    ("agents_failed", r.get::<_, i64>(2)? as f64),
                    ("sandboxes_running", r.get::<_, i64>(3)? as f64),
                ],
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
}

/// Sum CPU and memory over a namespace's running sandboxes, from the engine. Sandboxes whose
/// provider can't report are skipped; with none reporting there is no sample.
pub async fn sandbox_load(db: &Db, rt: &crate::sandbox::Runtime, ns: &str) -> Option<[(&'static str, f64); 2]> {
    let running: Vec<_> = crate::sandbox::list(db, ns).ok()?.into_iter().filter(|s| s.status == "running").collect();
    if running.is_empty() {
        return Some([("cpu_pct", 0.0), ("mem_mb", 0.0)]);
    }
    let reads = futures_util::future::join_all(running.iter().map(|s| crate::sandbox::stats(rt, s))).await;
    let got: Vec<_> = reads.into_iter().filter_map(|r| r.ok().flatten()).collect();
    if got.is_empty() {
        return None;
    }
    let cpu = got.iter().map(|s| s.cpu_pct).sum::<f64>();
    let mem = got.iter().map(|s| s.mem_bytes).sum::<u64>() as f64 / (1024.0 * 1024.0);
    Some([("cpu_pct", (cpu * 10.0).round() / 10.0), ("mem_mb", mem.round())])
}

/// One metric over a range, one point per step; `null` where nothing is known.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct MetricSeries {
    pub key: String,
    pub points: Vec<Option<f64>>,
}

/// Points start at `start` (unix minute) and are `step` minutes apart; the last one is the
/// current, unfinished minute's bucket.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct MetricsRange {
    #[ts(type = "number")]
    pub start: i64,
    #[ts(type = "number")]
    pub step: i64,
    pub series: Vec<MetricSeries>,
}

/// The current minute's values for one namespace, sent every 2 s on `metrics://tick`.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct MetricsTick {
    pub ns: String,
    #[ts(type = "number")]
    pub minute: i64,
    pub values: HashMap<String, f64>,
}

/// `keys` over the last `minutes` minutes (1 to 30 days), in `points` buckets (1 to 500).
pub fn query(db: &Db, ns: &str, keys: &[String], minutes: i64, points: usize) -> Result<MetricsRange> {
    if !(1..=RETENTION_DAYS * 1440).contains(&minutes) {
        return Err(KalypsoError::Invalid(format!("ask for 1 minute to {RETENTION_DAYS} days")));
    }
    if !(1..=500).contains(&points) {
        return Err(KalypsoError::Invalid("ask for 1 to 500 points".into()));
    }
    if let Some(bad) = keys.iter().find(|k| !known(k)) {
        return Err(KalypsoError::Invalid(format!("there is no metric called {bad}")));
    }
    let now = now_minute();
    // The minute in progress, and the one just finished, are rolled up fresh.
    rollup(db, now - 1, now)?;
    let step = (minutes + points as i64 - 1) / points as i64;
    let start = now - step * points as i64 + 1;
    let read = |key: &str| -> Result<Vec<(i64, f64)>> {
        db.with(|c| {
            let mut st = c.prepare("SELECT minute, value FROM metrics WHERE ns = ?1 AND key = ?2 AND minute BETWEEN ?3 AND ?4")?;
            let rows = st.query_map(rusqlite::params![ns, key, start, now], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    };
    let bucket = |minute: i64| ((minute - start) / step) as usize;
    let sums = |key: &str| -> Result<Vec<f64>> {
        let mut out = vec![0.0; points];
        for (m, v) in read(key)? {
            out[bucket(m)] += v;
        }
        Ok(out)
    };
    let mut series = Vec::with_capacity(keys.len());
    for key in keys {
        let points: Vec<Option<f64>> = if COUNTERS.contains(&key.as_str()) {
            sums(key)?.into_iter().map(Some).collect()
        } else if key == "error_pct" {
            let (errors, requests) = (sums("errors")?, sums("requests")?);
            errors.iter().zip(&requests).map(|(e, r)| if *r > 0.0 { Some(e / r * 100.0) } else { None }).collect()
        } else {
            let peak = PEAKS.contains(&key.as_str());
            let mut acc: Vec<Option<(f64, u32)>> = vec![None; points];
            for (m, v) in read(key)? {
                let slot = &mut acc[bucket(m)];
                *slot = Some(match *slot {
                    None => (v, 1),
                    Some((x, n)) if peak => (x.max(v), n),
                    Some((x, n)) => (x + v, n + 1),
                });
            }
            acc.into_iter().map(|a| a.map(|(x, n)| if peak { x } else { x / n as f64 })).collect()
        };
        series.push(MetricSeries { key: key.clone(), points });
    }
    Ok(MetricsRange { start, step, series })
}

/// The current minute, per namespace, after rolling it up. Namespaces with nothing to say
/// still get a tick, so a chart moves on to the new minute.
pub fn ticks(db: &Db) -> Result<Vec<MetricsTick>> {
    let now = now_minute();
    rollup(db, now - 1, now)?;
    db.with(|c| {
        let mut out: BTreeMap<String, HashMap<String, f64>> = BTreeMap::new();
        let mut st = c.prepare("SELECT id FROM namespaces")?;
        for ns in st.query_map([], |r| r.get::<_, String>(0))? {
            out.insert(ns?, HashMap::new());
        }
        let mut st = c.prepare("SELECT ns, key, value FROM metrics WHERE minute = ?1")?;
        let rows = st.query_map([now], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?)))?;
        for row in rows {
            let (ns, key, value) = row?;
            out.entry(ns).or_default().insert(key, value);
        }
        Ok(out.into_iter().map(|(ns, values)| MetricsTick { ns, minute: now, values }).collect())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');")?)).unwrap();
        db
    }

    /// A metered request `secs_ago` seconds ago.
    fn usage(db: &Db, ns: &str, secs_ago: i64, status: i64, tokens: i64, cost: i64, latency: i64) {
        db.with(|c| {
            c.execute(
                "INSERT INTO usage_events (ts, ns, key_id, source, provider, model, status, stream, input_tokens, output_tokens,
                   cache_write, cache_read, cost_micros, priced, latency_ms)
                 VALUES (datetime('now', ?1), ?2, 'k', 'box', 'anthropic', 'claude', ?3, 0, ?4, 0, 0, 0, ?5, 1, ?6)",
                rusqlite::params![format!("-{secs_ago} seconds"), ns, status, tokens, cost, latency],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn series<'a>(r: &'a MetricsRange, key: &str) -> &'a [Option<f64>] {
        &r.series.iter().find(|s| s.key == key).unwrap().points
    }

    #[test]
    fn gateway_usage_becomes_per_minute_buckets() {
        let db = env();
        // Pin the requests to the start of the current minute's predecessor, so the test
        // doesn't straddle a minute boundary.
        let secs = chrono::Utc::now().timestamp().rem_euclid(60);
        let into_last_minute = secs + 30;
        for latency in [100, 200, 300, 400, 1000] {
            usage(&db, "work", into_last_minute, 200, 1000, 50, latency);
        }
        usage(&db, "work", into_last_minute, 529, 0, 0, 50);
        usage(&db, "lab", into_last_minute, 200, 7, 1, 10);

        let keys: Vec<String> = ["requests", "errors", "tokens", "cost_micros", "latency_p95", "error_pct"].map(String::from).to_vec();
        let r = query(&db, "work", &keys, 15, 15).unwrap();
        assert_eq!(r.step, 1);
        assert_eq!(r.start, now_minute() - 14);
        let last = 13; // the minute before the current one
        assert_eq!(series(&r, "requests")[last], Some(6.0));
        assert_eq!(series(&r, "errors")[last], Some(1.0));
        assert_eq!(series(&r, "tokens")[last], Some(5000.0));
        assert_eq!(series(&r, "cost_micros")[last], Some(250.0));
        assert_eq!(series(&r, "latency_p95")[last], Some(1000.0));
        assert!((series(&r, "error_pct")[last].unwrap() - 100.0 / 6.0).abs() < 1e-9);
        // Quiet minutes are zero for counters and unknown for latency.
        assert_eq!(series(&r, "requests")[0], Some(0.0));
        assert_eq!(series(&r, "latency_p95")[0], None);
        assert_eq!(series(&r, "error_pct")[0], None);
        // The other namespace's traffic stays there.
        let lab = query(&db, "lab", &["requests".into()], 15, 15).unwrap();
        assert_eq!(lab.series[0].points.iter().flatten().sum::<f64>(), 1.0);

        // Rolling up again changes nothing.
        let now = now_minute();
        rollup(&db, now - 5, now).unwrap();
        let again = query(&db, "work", &keys, 15, 15).unwrap();
        assert_eq!(series(&again, "requests")[last], Some(6.0));
    }

    #[test]
    fn wide_ranges_sum_counters_and_average_gauges() {
        let db = env();
        let now = now_minute();
        record(&db, "work", now - 3, &[("agents_running", 2.0), ("requests", 4.0)]).unwrap();
        record(&db, "work", now - 2, &[("agents_running", 4.0), ("requests", 6.0)]).unwrap();
        record(&db, "work", now - 100, &[("agents_running", 9.0)]).unwrap();
        let r = query(&db, "work", &["agents_running".into(), "requests".into()], 60, 6).unwrap();
        assert_eq!(r.step, 10);
        assert_eq!(series(&r, "agents_running")[5], Some(3.0));
        assert_eq!(series(&r, "agents_running")[0], None, "nothing sampled then");
        assert_eq!(series(&r, "requests")[5], Some(10.0));
        // Out of range, and invalid asks.
        assert!(query(&db, "work", &["nope".into()], 60, 6).is_err());
        assert!(query(&db, "work", &["requests".into()], 60 * 24 * 31, 6).is_err());
        assert!(query(&db, "work", &["requests".into()], 60, 0).is_err());
    }

    #[test]
    fn agent_runs_and_states_are_counted() {
        let db = env();
        db.with(|c| {
            c.execute_batch(
                "INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network, status) VALUES ('sb','work','box','docker','img',1,512,'isolated','running');
                 INSERT INTO agents (id, ns, name, runtime, status) VALUES ('a1','work','scout','claude-sdk','running'), ('a2','work','fixer','claude-sdk','failed');
                 INSERT INTO agent_runs (id, agent_id, ns, attempt) VALUES ('r1','a1','work',1);
                 INSERT INTO agent_runs (id, agent_id, ns, attempt, ended_at, outcome) VALUES ('r2','a2','work',1, CURRENT_TIMESTAMP, 'crashed');",
            )?;
            Ok(())
        })
        .unwrap();
        let st = states(&db).unwrap();
        let work = &st.iter().find(|(ns, _)| ns == "work").unwrap().1;
        assert_eq!(work.map(|(_, v)| v), [1.0, 1.0, 1.0]);
        let lab = &st.iter().find(|(ns, _)| ns == "lab").unwrap().1;
        assert_eq!(lab.map(|(_, v)| v), [0.0, 0.0, 0.0]);

        record(&db, "work", now_minute(), work).unwrap();
        let ticks = ticks(&db).unwrap();
        let t = ticks.iter().find(|t| t.ns == "work").unwrap();
        assert_eq!(t.values.get("runs"), Some(&2.0));
        assert_eq!(t.values.get("crashes"), Some(&1.0));
        assert_eq!(t.values.get("agents_running"), Some(&1.0));
        assert!(ticks.iter().any(|t| t.ns == "lab" && t.values.is_empty()));
    }

    #[test]
    fn backfill_catches_up_and_retention_drops_old_buckets() {
        let db = env();
        usage(&db, "work", 3 * 3600, 200, 10, 1, 5);
        assert!(backfill(&db).unwrap() > 0);
        let r = query(&db, "work", &["requests".into()], 240, 4).unwrap();
        assert_eq!(r.series[0].points.iter().flatten().sum::<f64>(), 1.0);
        record(&db, "work", now_minute() - (RETENTION_DAYS + 1) * 1440, &[("agents_running", 1.0)]).unwrap();
        db.prune().unwrap();
        let left: i64 =
            db.with(|c| Ok(c.query_row("SELECT count(*) FROM metrics WHERE key = 'agents_running'", [], |r| r.get(0))?)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn percentile_is_nearest_rank() {
        assert_eq!(percentile(&[], 95.0), 0.0);
        assert_eq!(percentile(&[7], 95.0), 7.0);
        let v: Vec<i64> = (1..=100).collect();
        assert_eq!(percentile(&v, 95.0), 95.0);
        assert_eq!(percentile(&v, 50.0), 50.0);
    }
}
