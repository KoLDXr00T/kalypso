#!/usr/bin/env node
// kx (#146): the master agent's handle on KALYPSO. Installed as `kx`, and as `kx-agent` for the
// agent and plan commands it started with; `kx agent list` and `kx-agent list` are the same.
//
//   kx actions                       what you can do here, and what waits for the user's yes
//   kx sandbox|rule|budget|secret|provider|skill|mcp|board VERB ...   (see kx help)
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
import path from "node:path";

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
  kx memory recall ID | "words"                 read a memory in full, or search them
  kx memory remember "a lasting fact" [--private] [--about "one line"]
                                                save to memory (shared unless --private); nearly the same updates it
  kx-agent remember "a lasting fact"            the same as kx memory remember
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

const KX_USAGE = `usage: kx AREA VERB ...   (every change is checked like in the app, and some wait for the user's yes)
  kx actions                                   what you can do here, and which actions need approval
  kx agent ...                                 the crew and plans: the kx-agent commands below

  kx sandbox list | start NAME | stop NAME | delete NAME
  kx sandbox create NAME [--network isolated|namespace|internet] [--image I] [--cpu N] [--mem MB]
  kx rule list | delete RULE
  kx rule add NAME --rule TEXT [--category C] [--enforcement block|approve|warn] [--spec JSON]
  kx rule edit RULE [--name N] [--rule TEXT] [--enforcement E] [--enabled true|false] [--spec JSON]
  kx budget show | limit USD | uncap CAP_ID
  kx budget cap USD [--agent A | --sandbox S] [--period day|month|run] [--action pause|alert|downgrade] [--to MODEL]
  kx secret list | grant NAME AGENT | revoke NAME AGENT
  kx secret request NAME [--scope agent|on-request|namespace] [--why TEXT]
                                               the user types the value in the chat; you never see it
  kx provider list | models PROVIDER
  kx skill list | assign SKILL AGENT | unassign SKILL AGENT
  kx mcp list | assign SERVER AGENT | unassign SERVER AGENT
  kx board list | move TASK_ID queued|review|done|failed
  kx board create AGENT TITLE [--brief B] [--priority low|normal|high]
  kx board review TASK_ID approve|changes [--note TEXT]
  kx prompt list | assign PROMPT AGENT | unassign PROMPT AGENT
  kx prompt create NAME --content TEXT [--kind instruction|persona] [--description D]
  kx insight spend [--days N] | audit [--limit N]
  kx link list | send AGENT "message" [--wait SECONDS]   message an agent you're linked to`;

const PROG = path.basename(process.argv[1] || "kx-agent").replace(/\.mjs$/, "");

function die(msg, code = 2) {
  process.stderr.write(`${PROG}: ${msg}\n`);
  process.exit(code);
}

const args = process.argv.slice(2);
let cmd = args.shift();
// `kx agent list` is `kx-agent list`.
if (cmd === "agent") cmd = args.shift();
// `kx memory remember …` is `kx-agent remember …` (#129).
if (cmd === "memory") {
  const verb = args.shift();
  cmd = { list: "memories", recall: "recall", remember: "remember", update: "update-memory", forget: "forget" }[verb] ?? die(`kx memory has no "${verb ?? ""}": use list, recall, remember, update or forget`);
}
if (!cmd || cmd === "-h" || cmd === "--help" || cmd === "help") {
  process.stdout.write((PROG === "kx" ? `${KX_USAGE}\n\ncrew and plans (kx agent ... or kx-agent ...):\n${USAGE}` : USAGE) + "\n");
  process.exit(cmd ? 0 : 2);
}

/** Splits the rest into positionals and --flags (each flag takes one value). */
function parse(rest) {
  const pos = [];
  const flags = {};
  for (let i = 0; i < rest.length; i++) {
    // Switches take no value; every other --flag takes the next word.
    if (rest[i] === "--private") flags.private = true;
    else if (rest[i].startsWith("--")) flags[rest[i].slice(2)] = rest[++i] ?? "";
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
      { ...target, method, path: `${base}${path}`, headers: { authorization: `Bearer ${key}`, ...(process.env.KALYPSO_AGENT_ID ? { "x-kalypso-agent": process.env.KALYPSO_AGENT_ID } : {}), ...(data ? { "content-type": "application/json", "content-length": Buffer.byteLength(data) } : {}) } },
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

/** `kx AREA VERB ...` as the action and its arguments (gateway/kx.rs). */
function kxAction(area, verb, pos, flags) {
  const need = (n, what) => pos[n] ?? die(`missing ${what}\n\n${KX_USAGE}`);
  const usd = (v) => { const n = Number(v); return Number.isFinite(n) ? n : die(`"${v}" is not an amount in dollars`); };
  const opt = (v) => (v === undefined || v === "" ? undefined : v);
  const json = (v) => { if (v === undefined) return undefined; try { return JSON.parse(v); } catch { die(`--spec is not valid JSON: ${v}`); } };
  const bool = (v) => (v === undefined ? undefined : v === "true" ? true : v === "false" ? false : die(`--enabled takes true or false`));
  const key = `${area} ${verb}`;
  switch (key) {
    case "sandbox list": case "rule list": case "budget show": case "secret list": case "provider list":
    case "skill list": case "mcp list": case "board list":
      return [`${area}.${verb}`, {}];
    case "sandbox create":
      return ["sandbox.create", { name: need(0, "the sandbox's name"), network: opt(flags.network), image: opt(flags.image), cpu: flags.cpu && usd(flags.cpu), mem_mb: flags.mem && usd(flags.mem) }];
    case "sandbox start": case "sandbox stop": case "sandbox delete":
      return [`sandbox.${verb}`, { name: need(0, "the sandbox's name") }];
    case "rule add":
      return ["rule.add", { name: need(0, "the rule's name"), rule: flags.rule ?? die("say what the rule is with --rule"), category: opt(flags.category), enforcement: opt(flags.enforcement), spec: json(flags.spec) }];
    case "rule edit":
      return ["rule.edit", { id: need(0, "the rule (name or id)"), name: opt(flags.name), rule: opt(flags.rule), enforcement: opt(flags.enforcement), enabled: bool(flags.enabled), spec: json(flags.spec) }];
    case "rule delete":
      return ["rule.delete", { id: need(0, "the rule (name or id)") }];
    case "budget limit":
      return ["budget.limit", { usd: usd(need(0, "the monthly limit in dollars")) }];
    case "budget cap":
      return ["budget.cap", { usd: usd(need(0, "the cap in dollars")), agent: opt(flags.agent), sandbox: opt(flags.sandbox), period: opt(flags.period), action: opt(flags.action), downgrade_to: opt(flags.to) }];
    case "budget uncap":
      return ["budget.uncap", { id: need(0, "the cap's id (see kx budget show)") }];
    case "secret request":
      return ["secret.request", { name: need(0, "the secret's name"), scope: opt(flags.scope), why: opt(flags.why) }];
    case "secret grant": case "secret revoke":
      return [`secret.${verb}`, { name: need(0, "the secret's name"), agent: need(1, "the agent") }];
    case "provider models":
      return ["provider.models", { id: need(0, "the provider") }];
    case "skill assign": case "skill unassign": case "mcp assign": case "mcp unassign":
      return [`${area}.assign`, { name: need(0, `the ${area === "mcp" ? "server" : "skill"}`), agent: need(1, "the agent"), on: verb === "assign" }];
    case "board create":
      return ["board.create", { agent: need(0, "the agent"), title: need(1, "the task's title"), brief: opt(flags.brief), priority: opt(flags.priority) }];
    case "board move":
      return ["board.move", { id: need(0, "the task's id"), status: need(1, "where to move it") }];
    case "board review": {
      const verdict = need(1, "approve or changes");
      if (verdict !== "approve" && verdict !== "changes") die(`say approve or changes, not "${verdict}"`);
      return ["board.review", { id: need(0, "the task's id"), approve: verdict === "approve", note: flags.note ?? "" }];
    }
    case "prompt list":
      return ["prompt.list", {}];
    case "prompt create":
      return ["prompt.create", { name: need(0, "its name"), content: flags.content ?? die("say what it says with --content"), kind: opt(flags.kind), description: opt(flags.description) }];
    case "prompt assign": case "prompt unassign":
      return ["prompt.assign", { name: need(0, "the Playbook entry"), agent: need(1, "the agent"), on: verb === "assign" }];
    case "insight spend":
      return ["insight.spend", { days: flags.days && usd(flags.days) }];
    case "insight audit":
      return ["insight.audit", { limit: flags.limit && usd(flags.limit) }];
    default:
      return die(`kx has no "${key}"\n\n${KX_USAGE}`);
  }
}

// Links (#23): message the agents the user linked you to.
if (cmd === "link") {
  try {
    const verb = pos[0];
    if (verb === "list") {
      const all = await call("GET", "", undefined, "/_kalypso/links");
      process.stdout.write(all.length ? all.map((a) => `${a.name}\t${a.status}\tlink ${a.link}${a.reason ? ` (${a.reason})` : ""}\t${a.role}`).join("\n") + "\n" : "You have no links to other agents. The user adds them on the Links page.\n");
    } else if (verb === "send") {
      const to = pos[1];
      const text = pos.slice(2).join(" ").trim();
      if (!to || !text) die('usage: kx link send AGENT "message" [--wait SECONDS]');
      const r = await call("POST", `/${enc(to)}/message`, { text, wait: num(flags.wait, 300) }, "/_kalypso/links");
      process.stdout.write(report(r) + "\n");
    } else die('usage: kx link list | kx link send AGENT "message" [--wait SECONDS]');
  } catch (e) {
    die(e.message, 1);
  }
  process.exit(0);
}

const AREAS = ["sandbox", "rule", "budget", "secret", "provider", "skill", "mcp", "board", "prompt", "insight"];
if (cmd === "actions" || AREAS.includes(cmd)) {
  try {
    if (cmd === "actions") {
      const list = await call("GET", "", undefined, "/_kalypso/kx");
      process.stdout.write(list.map((a) => `${a.command}\n    ${a.does}${a.approval === "no" ? "" : ` (asks the user: ${a.approval})`}`).join("\n") + "\n");
    } else {
      const [action, body] = kxAction(cmd, pos[0] ?? die(`say what to do with ${cmd}\n\n${KX_USAGE}`), pos.slice(1), flags);
      const out = await call("POST", `/${action}`, body, "/_kalypso/kx");
      process.stdout.write(JSON.stringify(out, null, 2) + "\n");
    }
  } catch (e) {
    die(e.message, 1);
  }
  process.exit(0);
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
      const r = await call("POST", "", { text, about: flags.about, private: "private" in flags }, "/_kalypso/memory");
      process.stdout.write(`${r.updated ? "Updated" : "Remembered"} [${r.id}] ${r.about}${r.scope === "agent" ? " (private)" : ""}\n`);
      break;
    }
    case "memories": {
      const all = await call("GET", "", undefined, "/_kalypso/memory");
      process.stdout.write(all.length ? all.map((m) => `- [${m.id}] ${m.about}${m.scope === "agent" ? " (private)" : ""}`).join("\n") + "\n" : "Nothing saved yet.\n");
      break;
    }
    case "update-memory": {
      const text = pos.slice(1).join(" ").trim();
      if (!name || !text) die('usage: kx-agent update-memory ID "corrected fact"');
      await call("POST", `/${enc(name)}`, { text, about: flags.about }, "/_kalypso/memory");
      process.stdout.write(`Updated ${name}\n`);
      break;
    }
    case "recall": {
      const q = pos.join(" ").trim();
      if (!q) die('usage: kx memory recall ID | "words to look for"');
      const found = await call("GET", `/recall?q=${enc(q)}`, undefined, "/_kalypso/memory");
      process.stdout.write(found.length ? found.map((m) => `[${m.id}]${m.scope === "agent" ? " (private)" : ""} ${m.text}`).join("\n\n") + "\n" : "Nothing matches. Try other words.\n");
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
