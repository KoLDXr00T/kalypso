-- Crew delegation hardening (#160).
-- Who made the agent: 'user' (in the app) or 'kalypso' (the master agent, with kx-agent create),
-- the same values as tasks.created_by. Only kalypso's agents count toward its worker cap, and
-- stopping kalypso stops the ones it started.
ALTER TABLE agents ADD COLUMN created_by TEXT NOT NULL DEFAULT 'user';
-- Agents the master made before this column existed: their creation is in the audit log.
UPDATE agents SET created_by = 'kalypso'
 WHERE master = 0
   AND EXISTS (SELECT 1 FROM audit_log l WHERE l.ns = agents.ns AND l.action = 'master.agent.create' AND l.target = agents.name);

-- Whether the agent's first task (its `command`, on the model runtimes) has been delivered in
-- its current conversation, so a restart that resumes the conversation doesn't send it again.
ALTER TABLE agents ADD COLUMN task_sent INTEGER NOT NULL DEFAULT 0;
-- Agents that already ran got their task from the runner itself.
UPDATE agents SET task_sent = 1
 WHERE runtime IN ('claude-sdk', 'openai-compat') AND command != ''
   AND EXISTS (SELECT 1 FROM agent_runs r WHERE r.agent_id = agents.id);
