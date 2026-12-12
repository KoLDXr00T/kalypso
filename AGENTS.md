## Agent skills

### Issue tracker

Issues live as GitHub issues in this repo's GitHub Issues. See `docs/agents/issue-tracker.md`.

### Triage labels

Five canonical triage roles mapped to matching label strings. See `docs/agents/triage-labels.md`.

### Domain docs

single-context layout: one `GLOSSARY.md` at the repo root plus `docs/adr/`. See `docs/agents/domain.md`.

## Project conventions

- **Commits and PR titles** follow [Conventional Commits](https://www.conventionalcommits.org): `type(scope): subject`, lowercase subject, no trailing period. Types: `feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`. CI checks PR titles; PRs are squash-merged with the title as the commit.
- **Labels**: `area: *` for the subsystem (core, sandbox, agents, vault, gateway, policy, mesh, integrations, terminal, auth, ui, observability), `p0` / `p1` / `p2` for priority, plus the triage labels above.
- **Milestones** are the roadmap phases; the pinned [Roadmap](https://github.com/kalyppso/kalypso/issues/41) issue lists every issue per phase. Tick its box when an issue closes.
- **Architecture**: `docs/ARCHITECTURE.md` is the design reference; update the relevant section in the same PR as the change.
- **Types across IPC** are generated from Rust with `ts-rs` into `src/bindings/` by `cargo test`; commit them, don't edit them by hand. Every `invoke<T>` in `src/backend.ts` names only generated types (checked by `src/ipcTypes.test.ts`); `src/types.ts` is for UI and browser-preview shapes, reached through the `to*` converters.
- **Checks** before a PR: `npm run build` and `npm test`, and in `src-tauri/` `cargo fmt --check`, `cargo clippy --all-targets` and `cargo test`. Container tests run with `KALYPSO_TEST_RUNTIME=1` against Docker or Podman.

<!-- ASTRYX:START -->
Astryx v0.7.22 · 178 components
CLI: run every command as `npx astryx <cmd>` (shown below as `astryx ...`).

SETUP (once, in app entry e.g. main.tsx) — without these, components render unstyled:
  import "@astryxdesign/core/reset.css";
  import "@astryxdesign/core/astryx.css";

WORKFLOW — start every page from a template, never from scratch:
1. `astryx build "<idea>"` — names the template to scaffold from and the parts it lacks.
2. `astryx template <name> <path>` — scaffold it; keep its frame, gap and padding; replace the content.
3. `astryx component <Name>` to read props before using one; `astryx template <Block>` prints a block example to read for a part it lacks. Astryx names differ from other libraries: buttons, badges, tokens and tabs take their text in `label` (Text, Heading and Link take children), booleans start with `is` or `has` (`isOpen`, `isDisabled`), and every input takes `value` and `onChange`.
Changing an existing page? Keep it: skip step 2 and add components inside its sections; read a block example when it helps.
Before you deliver a build, run `astryx doctor --built <dir>`; don't deliver it if it fails.
When asked to share a page as one file, run `astryx experimental export <page.tsx>`: the file opens anywhere and its controls work; `--reverse` gets the source back.

RULES:
- No <div> — components handle all layout and spacing.
- Read `astryx docs layout` before changing a template's frame.
- Dense data = rows (Table, List/Item), not Card-wrapped lists. Badge = counts only.
- Style with component props first, then tokens (var(--color-*|--spacing-*|--radius-*)). No raw hex/px. No StyleX/Tailwind compiler here — don't use xstyle/utility classes directly. Some templates use StyleX and need a compiler plugin; see `astryx docs styling-overview`.
- Palettes and custom colors go through the theme, never :root overrides; so does a denser or roomier app, never gap and padding changes page by page. A change to one kind of part (the sidebar, its selected item, the gaps in a form) is a theme change too, not props on one page. Run `astryx theme add <slug>` to import; in code, extend an imported theme to customize it; `theme eject <slug>` only forks source. See `astryx docs theme`.
- SELF-CHECK: re-read the file; replace any raw <div>/<span>, imported .css/@apply, or hardcoded #hex/px with the component or a token.

`astryx help` lists every command. Key ones beyond the workflow:
  search "<query>"   find any component / hook / doc / template
  discover <words>   integrations you could add
  docs <topic>       getting-started, principles, tokens, theme … (`astryx docs` lists all)
  docs cli           commands and API reference
  docs authoring     build an integration package, and every field it holds
  upgrade --from <old version> --apply   run after a dependency bump
To remove this block, run `astryx init --remove-agents`, which removes it from the agent files at the project root and in the folder you run it in; from any other file it leaves, delete everything from ASTRYX:START to ASTRYX:END.
<!-- ASTRYX:END -->
