import { openSetup } from "./Setup";
import { Bot, Boxes, Cable, Check, ChevronRight, KanbanSquare, KeyRound, ShieldCheck, SquareTerminal, type LucideIcon } from "lucide-react";
import { useNamespaced, useStore } from "../store";
import { ClickableCard } from "@astryxdesign/core/ClickableCard";
import { Card } from "@astryxdesign/core/Card";
import { Button } from "@astryxdesign/core/Button";
import { Heading } from "@astryxdesign/core/Heading";
import { Text } from "@astryxdesign/core/Text";
import { Grid } from "@astryxdesign/core/Grid";
import { Icon } from "@astryxdesign/core/Icon";
import { HStack, VStack } from "@astryxdesign/core/Stack";
import { ContributionGraph } from "../components/ContributionGraph";
import { isLive, openUrl, useBudgetOverview } from "../backend";
import { BudgetBlocks } from "./Budget";
import type { ViewId } from "../types";
import { useChanges } from "../changesData";
import { engineDown, useEngine } from "../engine";

// Quick actions open the target page with its create form already showing.
const ACTIONS: { view: ViewId | "terminal"; label: string; hint: string; icon: LucideIcon; compose: boolean }[] = [
  { view: "agents", label: "New agent", hint: "Pick a model, sandbox and tools", icon: Bot, compose: true },
  { view: "tracker", label: "New task", hint: "Hand work to an agent", icon: KanbanSquare, compose: true },
  { view: "sandboxes", label: "New sandbox", hint: "An isolated container", icon: Boxes, compose: true },
  { view: "secrets", label: "Add secret", hint: "Encrypted, handed over as a file", icon: KeyRound, compose: true },
  { view: "policies", label: "New policy", hint: "A guardrail in plain language", icon: ShieldCheck, compose: true },
  { view: "connections", label: "New connection", hint: "Link agents and tools", icon: Cable, compose: true },
  { view: "terminal", label: "Open terminal", hint: "A shell inside a sandbox", icon: SquareTerminal, compose: false },
];

export function Overview() {
  const { state, dispatch } = useStore();
  const { namespace, repos } = useNamespaced();
  const repoIds = new Set(repos.map((r) => r.id));
  const nsCommits = state.commits.filter((c) => repoIds.has(c.repoId));
  // The desktop app's year of commits from GitHub (#29).
  const { data: changes } = useChanges(state.ns);
  const { overview: budget } = useBudgetOverview(state.ns);

  return (
    <VStack gap={6}>
        <HStack gap={4}>
          <VStack gap={1}>
            <Heading level={1}>Today</Heading>
            {namespace?.description && <Text color="secondary">{namespace.description}</Text>}
          </VStack>
        </HStack>
        <BudgetBlocks overview={budget} />

        <Grid columns={{ minWidth: 220, repeat: "fill" }} gap={3}>
          {ACTIONS.map(({ view, label, hint, icon, compose }) => (
            <ClickableCard key={label} label={label} padding={4} onClick={() => dispatch(view === "terminal" ? { type: "openTool", tool: "terminal" } : { type: "view", view, compose })}>
              <HStack gap={3}>
                <Icon icon={icon} size="md" color="secondary" />
                <VStack gap={0.5}>
                  <Text weight="semibold">{label}</Text>
                  <Text type="supporting" color="secondary" maxLines={1}>{hint}</Text>
                </VStack>
              </HStack>
            </ClickableCard>
          ))}
        </Grid>

        {isLive() && <GettingStarted />}
        {/* The year of commits: sample history in the preview, GitHub through the core in the app (#29). */}
        {!isLive() && <ContributionGraph commits={nsCommits} seed={state.ns.length * 131 + 7} />}
        {isLive() && changes && changes.contributions.length > 0 && <ContributionGraph commits={[]} seed={0} history={false} counts={changes.contributions} />}
    </VStack>
  );
}

/** What a new namespace still needs before an agent can do real work. Hidden once it's all done. */
function GettingStarted() {
  const { state, dispatch } = useStore();
  const { sandboxes, agents, secrets, policies } = useNamespaced();
  const engine = useEngine();
  const connected = !!engine && !engineDown(engine);

  const steps: { done: boolean; title: string; hint: string; go: () => void; cta: string }[] = [
    {
      done: connected,
      title: "Connect a container engine",
      hint: engine === "starting" ? "Starting Podman…" : connected ? `${engine[0].toUpperCase()}${engine.slice(1)} is connected.` : "Install and start Docker or Podman. KALYPSO finds it on its own.",
      go: () => openUrl("https://podman-desktop.io/downloads"), cta: "Get Podman",
    },
    {
      done: secrets.some((s) => /_API_KEY$/.test(s.key)),
      title: "Add a model key",
      hint: "For example ANTHROPIC_API_KEY, with the gateway scope. Agents never see it.",
      go: () => dispatch({ type: "view", view: "secrets", compose: true }), cta: "Add secret",
    },
    {
      done: sandboxes.length > 0,
      title: "Create a sandbox",
      hint: "For Claude agents, use the image ghcr.io/kalyppso/agent-runner:latest.",
      go: () => dispatch({ type: "view", view: "sandboxes", compose: true }), cta: "New sandbox",
    },
    {
      done: agents.length > 0,
      title: "Create an agent",
      hint: "Give it a task, and it starts working in its sandbox.",
      go: () => dispatch({ type: "view", view: "agents", compose: true }), cta: "New agent",
    },
    {
      done: policies.length > 0,
      title: "Review your policies",
      hint: "Guardrails every tool call is checked against.",
      go: () => dispatch({ type: "view", view: "policies" }), cta: "Rules",
    },
  ];
  const left = steps.filter((s) => !s.done).length;
  if (engine === null || left === 0) return null;

  return (
    <Card padding={5}>
      <HStack gap={3}>
        <Heading level={3}>Getting started in {state.ns}</Heading>
        <span className="spacer" />
        <Text type="supporting" color="secondary">{steps.length - left} of {steps.length} done</Text>
        <Button size="sm" label="Open setup" onClick={openSetup} />
      </HStack>
      <ol className="gs-steps">
        {steps.map((s, i) => (
          <li key={s.title} className={s.done ? "done" : ""}>
            <span className="gs-mark" aria-hidden>{s.done ? <Check size={13} /> : i + 1}</span>
            <div className="gs-text">
              <div>{s.title}</div>
              <div className="faint small">{s.hint}</div>
            </div>
            {!s.done && <Button size="sm" variant="ghost" label={s.cta} endContent={<Icon icon={ChevronRight} size="sm" />} onClick={s.go} />}
          </li>
        ))}
      </ol>
    </Card>
  );
}
