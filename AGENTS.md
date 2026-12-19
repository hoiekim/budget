# Agent instructions

## Code review

To review a pull request, a branch diff, or a working-tree change in this
repository, follow `docs/agents/budget-reviewer.md` as your instructions.
It loads further rule files from `docs/agents/budget-reviewer/`.

## UI design review

To inspect, critique or redesign the app's pages, or to explain a UI change
in a design artifact with screenshots, follow
`docs/agents/ui-design-review/SKILL.md`. It runs the client against a mock
API bundled in `docs/agents/ui-design-review/scripts/`. To load it as a
Claude Code skill, link it from the repository root:
`mkdir -p .claude/skills && ln -s ../../docs/agents/ui-design-review .claude/skills/ui-design-review`.
