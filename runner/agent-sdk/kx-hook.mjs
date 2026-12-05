#!/usr/bin/env node
// Claude Code's PreToolUse hook in KALYPSO sandboxes (#15). Claude Code runs it before every
// tool call with the call on stdin; it hands the call to claude-code.mjs (KALYPSO_HOOK_URL),
// which asks KALYPSO's policy engine, and prints the answer for Claude Code.
//
// Exit code 2 blocks the call, so anything that goes wrong here blocks it too: fail closed.

import http from "node:http";

const deny = (why) => {
  process.stderr.write(`${why}\n`);
  process.exit(2);
};

const url = process.env.KALYPSO_HOOK_URL;
if (!url) deny("KALYPSO's policy check isn't set up for this agent, so the call was blocked.");

let input = "";
for await (const chunk of process.stdin) input += chunk;

// No timeout of its own: an approval holds the answer until you decide (Claude Code's hook
// timeout still applies).
const req = http.request(url, { method: "POST", headers: { "content-type": "application/json", "content-length": Buffer.byteLength(input) } }, (res) => {
  let body = "";
  res.on("data", (c) => (body += c));
  res.on("end", () => {
    if (res.statusCode !== 200) deny(`KALYPSO could not check this call (${res.statusCode}).`);
    try {
      JSON.parse(body);
    } catch {
      deny("KALYPSO's policy check answered with something unreadable.");
    }
    process.stdout.write(body);
    process.exit(0);
  });
});
req.on("error", (e) => deny(`KALYPSO's policy check is unreachable: ${e.message}`));
req.end(input);
