#!/usr/bin/env node
// kx-agent: the master agent's handle on the namespace's other agents.
//
//   kx-agent list
//   kx-agent create NAME --role "what it does" [--model M] [--effort low|medium|high] [--repo owner/name] [--task "first task"] [--max-turns N]
//   kx-agent send NAME "message" [--wait 100]     start it if needed, send, wait for the answer to this message
//   kx-agent wait NAME [--timeout 100]            wait for its current work to finish
//   kx-agent log NAME [--limit 30]                what it said and did most recently
//   kx-agent start NAME | stop NAME | delete NAME
//   kx-agent remember "fact" | memories | update-memory ID "fact" | forget ID
//   kx-agent plan | task | plan-wait | plan-show | steer | plan-stop | task-* | cancel | retry | reassign   (see --help)
//
// KALYPSO does the work (and checks that the caller is the master agent); this only asks.

import fs from "node:fs";
import http from "node:http";

// Default wait, in seconds: under the shell tool's limit on both runtimes (120 s), so the tool
// never kills kx-agent mid-wait. Same as DEFAULT_WAIT in src-tauri/src/agent/master.rs.
const WAIT = 100;
const SOCK = process.env.KALYPSO_GATEWAY_SOCK || "/run/kalypso/gateway/gateway.sock";
const KEY_FILE = process.env.KALYPSO_GATEWAY_KEY_FILE || "/run/kalypso/secrets/KALYPSO_GATEWAY_KEY";
const RELAY = process.env.KALYPSO_GATEWAY_URL;

const USAGE = `usage:
  kx-agent list
  kx-agent create NAME --role "what it does" [--model M] [--effort low|medium|high] [--repo owner/name] [--task "first task"] [--max-turns N]
  kx-agent send NAME "message" [--wait SECONDS]   (default: wait up to 100s for the answer; --wait 0 returns at once)
  kx-agent wait NAME [--timeout SECONDS]
  kx-agent log NAME [--limit N]
  kx-agent start NAME | stop NAME | delete NAME
  kx-agent remember "a lasting fact"            save to your memory (if the user allows it)
  kx-agent update-memory ID "corrected fact"    change one
  kx-agent forget ID                            remove one
  kx-agent memories                             what you remember, with IDs

plans (work the user can follow on the Board):
  kx-agent plan "what the whole request is"     start a plan; prints its ID
  kx-agent task PLAN_ID AGENT "step" --brief "what done looks like" [--after TASK_ID,...]
                                                one step for one agent; --after makes it wait for others
  kx-agent plan-wait PLAN_ID [--timeout S]      wait until every step has finished, then show the results
  kx-agent plan-show PLAN_ID                    where each step stands now
  kx-agent task-wait TASK_ID | task-show TASK_ID | task-log TASK_ID
  kx-agent cancel TASK_ID | retry TASK_ID | reassign TASK_ID AGENT
  kx-agent steer PLAN_ID "new instructions"     pass the user's change on to the running and waiting steps
  kx-agent plan-stop PLAN_ID                    cancel every step that hasn't finished`;

function die(msg, code = 2) {
  process.stderr.write(`kx-agent: ${msg}\n`);
  process.exit(code);
}

const args = process.argv.slice(2);
const cmd = args.shift();
if (!cmd || cmd === "-h" || cmd === "--help") {
  process.stdout.write(USAGE + "\n");
  process.exit(cmd ? 0 : 2);
}

/** Splits the rest into positionals and --flags (each flag takes one value). */
function parse(rest) {
  const pos = [];
  const flags = {};
  for (let i = 0; i < rest.length; i++) {
    if (rest[i].startsWith("--")) flags[rest[i].slice(2)] = rest[++i] ?? "";
    else pos.push(rest[i]);
  }
  return { pos, flags };
}
const { pos, flags } = parse(args);
const name = pos[0];
const needName = () => name || die(`name the agent\n\n${USAGE}`);
const num = (v, d) => (v === undefined ? d : Number.isFinite(Number(v)) ? Number(v) : die(`"${v}" is not a number`));

let key;
try {
  key = fs.readFileSync(KEY_FILE, "utf8").trim();
} catch {
  die("this sandbox has no KALYPSO gateway key", 1);
}
const target = fs.existsSync(SOCK)
  ? { socketPath: SOCK }
  : RELAY
    ? (() => { const u = new URL(RELAY); return { host: u.hostname, port: Number(u.port || 80) }; })()
    : die("this sandbox can't reach KALYPSO (no gateway socket, no KALYPSO_GATEWAY_URL)", 1);

function call(method, path, body, base = "/_kalypso/agents") {
  return new Promise((resolve, reject) => {
    const data = body === undefined ? undefined : JSON.stringify(body);
    const req = http.request(
      { ...target, method, path: `${base}${path}`, headers: { authorization: `Bearer ${key}`, ...(data ? { "content-type": "application/json", "content-length": Buffer.byteLength(data) } : {}) } },
      (res) => {
        let text = "";
        res.setEncoding("utf8");
        res.on("data", (c) => (text += c));
        res.on("end", () => {
          let json;
          try { json = JSON.parse(text); } catch { json = { error: text.trim() || `KALYPSO answered ${res.statusCode}` }; }
          if (res.statusCode >= 400) reject(new Error(json.error || `KALYPSO answered ${res.statusCode}`));
          else resolve(json);
        });
      },
    );
    req.on("error", (e) => reject(new Error(`couldn't reach KALYPSO: ${e.message}`)));
    req.end(data);
  });
}

const line = (a) => `${a.name}\t${a.status}${a.reason ? ` (${a.reason})` : ""}\t${a.model}\t${a.role}${a.repo ? `\trepo ${a.repo}` : ""}`;
const enc = encodeURIComponent;

/** What an agent answered: its text, then how the work ended. */
function report(r) {
  const out = [];
  if (r.reply) out.push(r.reply);
  if (r.result) out.push(`[${r.name}: ${r.result}]`);
  if (r.error) out.push(`[${r.name} failed: ${r.error}]`);
  if (r.timed_out) out.push(`[${r.name} is still working after the wait. Check again with: kx-agent wait ${r.name}]`);
  if (!out.length) out.push(`[${r.name} is ${r.status}${r.reason ? `: ${r.reason}` : ""}]`);
  return out.join("\n");
}

/** One task: where it stands and, once it's finished, what the agent said. */
function taskReport(t) {
  const head = `${t.id}\t${t.status}\t${t.agent}\t${t.title}${t.attempts > 1 ? `\t(attempt ${t.attempts})` : ""}`;
  const out = [head];
  if (t.note) out.push(`  note: ${t.note}`);
  if (t.result && t.status !== "running") out.push(`  result: ${t.result.replace(/\n/g, "\n          ")}`);
  if (t.timed_out) out.push(`  (still ${t.status} after the wait; check again with: kx-agent task-wait ${t.id})`);
  return out.join("\n");
}

/** A plan: each task, then how many are still open. */
function planReport(p) {
  const out = [`Plan ${p.id}: ${p.title}`];
  for (const t of p.tasks) out.push(taskReport(t));
  out.push(p.open ? `${p.open} still open${p.timed_out ? " after the wait" : ""}. Check again with: kx-agent plan-wait ${p.id}` : "All tasks have finished.");
  return out.join("\n");
}

try {
  switch (cmd) {
    case "list": {
      const agents = await call("GET", "");
      process.stdout.write(agents.length ? agents.map(line).join("\n") + "\n" : "No other agents yet. Create one with: kx-agent create NAME --role \"...\"\n");
      break;
    }
    case "create": {
      needName();
      if (!flags.role) die('say what the agent is for with --role "..."');
      const a = await call("POST", "", { name, role: flags.role, model: flags.model, effort: flags.effort, repo: flags.repo, task: flags.task, max_turns: flags["max-turns"] === undefined ? undefined : num(flags["max-turns"]) });
      process.stdout.write(`Created ${line(a)}\n${flags.task ? "It has started on its task." : `Give it work with: kx-agent send ${a.name} "..."`}\n`);
      break;
    }
    case "send": {
      needName();
      const text = pos.slice(1).join(" ").trim();
      if (!text) die("say what to send, in quotes");
      process.stdout.write(report(await call("POST", `/${enc(name)}/message`, { text, wait: num(flags.wait, WAIT) })) + "\n");
      break;
    }
    case "wait":
      needName();
      process.stdout.write(report(await call("GET", `/${enc(name)}?wait=${num(flags.timeout, WAIT)}`)) + "\n");
      break;
    case "log": {
      needName();
      const r = await call("GET", `/${enc(name)}?limit=${num(flags.limit, 30)}`);
      process.stdout.write(`${line(r)}\n${(r.log || []).map((e) => `${e.kind}: ${e.text}`).join("\n") || "(nothing yet)"}\n`);
      break;
    }
    case "start":
    case "stop": {
      needName();
      const a = await call("POST", `/${enc(name)}/${cmd}`, {});
      process.stdout.write(`${a.name} is ${a.status}${a.reason ? ` (${a.reason})` : ""}\n`);
      break;
    }
    case "delete":
      needName();
      await call("DELETE", `/${enc(name)}`);
      process.stdout.write(`Deleted ${name}\n`);
      break;
    case "remember": {
      const text = pos.join(" ").trim();
      if (!text) die("say what to remember, in quotes");
      const r = await call("POST", "", { text }, "/_kalypso/memory");
      process.stdout.write(`Remembered: ${r.saved}\n`);
      break;
    }
    case "memories": {
      const all = await call("GET", "", undefined, "/_kalypso/memory");
      process.stdout.write(all.length ? all.map((m) => `- [${m.id}] ${m.text}`).join("\n") + "\n" : "Nothing saved yet.\n");
      break;
    }
    case "update-memory": {
      const text = pos.slice(1).join(" ").trim();
      if (!name || !text) die('usage: kx-agent update-memory ID "corrected fact"');
      await call("POST", `/${enc(name)}`, { text }, "/_kalypso/memory");
      process.stdout.write(`Updated ${name}\n`);
      break;
    }
    case "forget": {
      needName();
      await call("DELETE", `/${enc(name)}`, undefined, "/_kalypso/memory");
      process.stdout.write(`Forgot ${name}\n`);
      break;
    }
    // ---------- Plans (#89): delegated work as Board tasks ----------
    case "plan": {
      const title = pos.join(" ").trim();
      if (!title) die('name the plan, in quotes: kx-agent plan "Add rate limiting and update the docs"');
      const p = await call("POST", "", { title }, "/_kalypso/plans");
      process.stdout.write(`Plan ${p.id}: ${p.title}\nAdd its steps with: kx-agent task ${p.id} AGENT "step" --brief "what done looks like" [--after TASK_ID,...]\n`);
      break;
    }
    case "task": {
      const [plan, agent, ...words] = pos;
      const title = words.join(" ").trim();
      if (!plan || !agent || !title) die('usage: kx-agent task PLAN_ID AGENT "step title" --brief "what done looks like" [--after TASK_ID,...]');
      const after = (flags.after || "").split(",").map((s) => s.trim()).filter(Boolean);
      const t = await call("POST", `/${enc(plan)}/tasks`, { agent, title, brief: flags.brief || "", after }, "/_kalypso/plans");
      process.stdout.write(`Task ${t.id} for ${t.agent}: ${t.title}${after.length ? ` (starts after ${after.join(", ")})` : " (starts now)"}\n`);
      break;
    }
    case "plan-wait": {
      if (!name) die("usage: kx-agent plan-wait PLAN_ID [--timeout SECONDS]");
      const p = await call("GET", `/${enc(name)}?wait=${num(flags.timeout, WAIT)}`, undefined, "/_kalypso/plans");
      process.stdout.write(planReport(p) + "\n");
      break;
    }
    case "plan-show": {
      if (!name) die("usage: kx-agent plan-show PLAN_ID");
      process.stdout.write(planReport(await call("GET", `/${enc(name)}`, undefined, "/_kalypso/plans")) + "\n");
      break;
    }
    case "steer": {
      const text = pos.slice(1).join(" ").trim();
      if (!name || !text) die('usage: kx-agent steer PLAN_ID "the new instructions"');
      const r = await call("POST", `/${enc(name)}/steer`, { text }, "/_kalypso/plans");
      process.stdout.write(`Passed on to ${r.running} running and ${r.waiting} waiting step${r.running + r.waiting === 1 ? "" : "s"}.\n`);
      break;
    }
    case "plan-stop": {
      if (!name) die("usage: kx-agent plan-stop PLAN_ID");
      const r = await call("POST", `/${enc(name)}/stop`, {}, "/_kalypso/plans");
      process.stdout.write(`Stopped ${r.stopped} step${r.stopped === 1 ? "" : "s"}.\n`);
      break;
    }
    case "task-wait":
    case "task-show": {
      if (!name) die(`usage: kx-agent ${cmd} TASK_ID`);
      const q = cmd === "task-wait" ? `?wait=${num(flags.timeout, WAIT)}` : "";
      process.stdout.write(taskReport(await call("GET", `/${enc(name)}${q}`, undefined, "/_kalypso/tasks")) + "\n");
      break;
    }
    case "task-log": {
      if (!name) die("usage: kx-agent task-log TASK_ID [--limit N]");
      const events = await call("GET", `/${enc(name)}/log?limit=${num(flags.limit, 40)}`, undefined, "/_kalypso/tasks");
      process.stdout.write((events.map((e) => `${e.kind}: ${e.text}`).join("\n") || "(not handed over yet)") + "\n");
      break;
    }
    case "cancel":
    case "retry": {
      if (!name) die(`usage: kx-agent ${cmd} TASK_ID`);
      process.stdout.write(taskReport(await call("POST", `/${enc(name)}/${cmd}`, {}, "/_kalypso/tasks")) + "\n");
      break;
    }
    case "reassign": {
      const agent = pos[1];
      if (!name || !agent) die("usage: kx-agent reassign TASK_ID AGENT");
      process.stdout.write(taskReport(await call("POST", `/${enc(name)}/reassign`, { agent }, "/_kalypso/tasks")) + "\n");
      break;
    }
    default:
      die(`unknown command "${cmd}"\n\n${USAGE}`);
  }
} catch (e) {
  die(e.message, 1);
}
