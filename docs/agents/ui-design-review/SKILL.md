---
name: ui-design-review
description: Look at the budget app's pages the way a user sees them and improve them. Runs the client against a mock API, takes phone and wide screenshots, analyzes what is unclear or inconsistent, proposes options with a recommendation, builds the change with tests, and explains it in a design artifact with before/after screenshots and self-answered questions. Use it whenever someone asks to inspect, analyze, critique, rethink, redesign or polish a page or component of this app; says a screen is confusing, cluttered, awkward, inconsistent, "not visually intuitive" or broken on narrow screens; sends screenshots with visual feedback; or wants design options, mockups, or a design doc or artifact with screenshots, even if they never say "design review".
---

# UI design review

The loop: **run** the app on mock data → **look** at real screenshots →
**analyze** → **propose** and decide → **build** → **explain** it in a design
artifact → **iterate** on feedback → **ship** under the repo's rules.

The user judges the work by the pictures and by how well each of their points
is answered, so every claim you make about the UI should come from a
screenshot you took and read, and every point they raised should get an
answer.

Paths below are relative to the repository root; `<scratch>` is your scratch
or temporary directory.

## 1. Run the app on mock data

The real server needs a database and real data. The bundled mock serves the
same `/api` routes with made-up data that repeats exactly between runs.

```bash
cd "$(git rev-parse --show-toplevel)"
MOCK_API_PORT=3105 bun docs/agents/ui-design-review/scripts/mock-api.ts > <scratch>/mock.log 2>&1 &
echo "mock $!"
MOCK_API_PORT=3105 ./node_modules/.bin/vite --config docs/agents/ui-design-review/scripts/vite.mock.config.ts --port 3100 > <scratch>/vite.log 2>&1 &
echo "vite $!"
sleep 5; curl -s localhost:3100/api/login    # {"status":"success",...} as user "demo"
```

- Note both PIDs; they are what you stop at the end. Start each server as its
  own command, as above: `cd … && server &` or `bunx vite &` would put a
  wrapper's PID in `$!`, and killing it leaves the server running.
- Pick ports nothing else uses; the pair above keeps clear of the real dev
  setup (3000 and 3005). Vite's `root` is relative, so start it from the
  repository root.
- The data covers most states a page can be in: six kinds of budget, eleven
  accounts of every type (an archived and a hidden one among them), and one
  transaction in each state (unsorted, suggested category, split, long names,
  income, manual, recurring confirmed and suggested, transfer confirmed,
  suggested and unpaired). Crafted transactions have readable ids, e.g.
  `/transaction-detail?transaction_id=tx-costco` opens the split. The header
  comment lists the rest.
- Charts, snapshots and holdings start empty. To add or change data, copy
  `mock-api.ts` into `<scratch>`, edit the copy and run that; the bundled file
  stays as is. Craft rows for the edge cases you want to show.
- Edits and new rows are kept in memory until the mock restarts: budgets,
  sections and categories; transaction, account and split edits; new splits,
  manual transactions and manual accounts; transfers paired, confirmed or
  rejected; recurrings created, confirmed, changed or dismissed; charts and
  API keys. Investments, snapshots, sharing and bank links aren't mocked and
  answer `failed` with a message, so a flow through them shows an error, not
  the app's real behaviour. A route the mock doesn't know prints
  `mock-api: no handler for …` to its log: read the log when a page breaks.

## 2. Look before you judge

Take screenshots with `scripts/shoot.cjs`, driven by a JSON spec (the format
is at the top of the script):

```bash
NODE_PATH=$(npm root -g) node docs/agents/ui-design-review/scripts/shoot.cjs <scratch>/spec.json
```

- Shoot each page at **390** (a phone), **320** (the narrowest phone) and
  **1280×800** (three panes side by side). Scale 2 for pictures the user will
  see, 1 for your own checks.
- Pages that need an id: click through from the list (`click` with `text`),
  then `goto` the next path with `keepParams`.
- An element crop (`clip`) taller than the viewport gets the fixed tab bar
  drawn over its bottom: use a tall viewport (`"height": 1400`) for crops.
- Open every picture with your file-reading tool and describe what you see
  before deciding anything. Read the script's output too: page errors and
  console errors are findings.
- Name these first shots `before-NN-*.png` and keep them; the artifact
  needs them after the code has changed.

## 3. Analyze

Read the page's code and its siblings' so you know which components and
classes exist, then go through `references/checklist.md` with the
screenshots open. For each finding note what you see, where (shot and
element), why it matters to someone using the page, and what to change.

- Keep apart what the user asked for, what they said is fine (keep that
  pattern, but you may still offer alternatives), and what you found yourself.
- Before calling a number or chart a bug, check the data behind it. If it
  shows rows you crafted, make sure the problem is the app's and not your
  data's, or say it is unconfirmed.
- Check data consumers before proposing to remove a calculation or field:
  dashboards and other pages may read it.

## 4. Propose and decide

- Where the request leaves a choice open or two asks pull against each other,
  pick an answer, build it, and write the question and answer down for the
  artifact's "Questions I answered myself". Mark the ones the user would
  likely want to decide. Ask before building only when a choice would be
  costly to undo or the user asked to be consulted first.
- When the user asks for options, or a part of the page has a real trade-off,
  sketch two or three, recommend one, and say why with evidence from the app
  (what it matches, what it costs, which data it can't show) and when another
  option would win.
- If the request is for analysis and options only, stop after the artifact;
  don't change code.

## 5. Build

- Follow `docs/CODE_STYLE.md`, `docs/DESIGN_PATTERNS.md` and
  `docs/TESTING.md`. Reuse the app's components and classes over new ones.
- Test behaviour, not markup: Bun with happy-dom and the helpers in
  `scripts/test-render.tsx`. When ordering matters (a press that moves
  something while an input has focus), put each event in its own `act()`,
  as a browser renders between them.
- Mutation-check new tests: undo the fix and see each one fail.
- Run `bun run lint`, `bun run typecheck`, `bun run test:coverage < /dev/null`
  and `bun run build-client`. ESLint is the only formatter here: don't run
  prettier, which reflows lines the change doesn't touch.
- Try CSS in the source files and let Vite reload the page. Styles injected
  at runtime don't always repaint (a select's `text-overflow` doesn't), which
  makes an experiment look like it failed.
- Re-shoot with the same specs as `after-NN-*.png`, at 390 and 320 and wide,
  and look at them. Fix what looks off before showing anyone.

## 6. Explain it in a design artifact

Follow `references/artifact.md`: start from `assets/artifact-template.html`,
pair before and after shots per page, answer feedback point by point, include
options and the questions you answered, and say what was and wasn't checked.
Look at the artifact's own screenshots before sharing it. If your environment
can publish pages, create it once and update the same page every round after;
otherwise hand the user the folder with its `index.html`.

## 7. Iterate on feedback

- Reproduce what the user saw first: same page, width and data. A screenshot
  they send may show the artifact's sketch rather than the app; say which.
- Answer every point: done, or not changed and why. Each round goes at the
  top of the artifact as a new section, with fresh after shots.
- When asked for a consistency pass, walk every page you touched at 390 and
  320 and compare type sizes, paddings, labels, hovers and alignment across
  sibling pages, then fix what differs without a reason.

## 8. Ship

Follow the repository's and the session's own rules for branches, commits,
pull requests and review (`AGENTS.md` names the code reviewer). Screenshots go
to the user and into the artifact, not into commits. The artifact is private
to the user, so don't link it in a pull request unless they ask.

## 9. Clean up

Stop the mock API and Vite by the PIDs you noted, then check the ports are
closed (`curl localhost:3100` fails). Leave other processes alone.

## Reporting

End each round with the artifact's link or path, the main changes in a few
lines, the questions left for the user, and anything not checked.
