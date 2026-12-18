# What to look for

Go through this list with the screenshots open, at 390, 320 and wide. Each item
comes with what it looked like the first time in this app, so you know the
shape of the problem. A finding should name what you see, where (shot and
element), why it matters to someone using the page, and what to change.

## Structure

- **Does a child page read as a child?** Budget Details used the same rows and
  fold pattern as Budgets, so the two looked like one page. Give the child a
  summary card on top (its parent's row, expanded) and a different body.
- **Can you tell where a group starts and ends?** Folded sections hid the
  budget → section → category tree. Always-open groups, each with its name as
  a title over a card, show it. Avoid repeating a parent's bar in every group.
- **One place to edit one thing.** Three settings pages (budget, section,
  category) were consolidated into one. An edit button on every row competes
  with the row's own tap target.
- **Every block has a label.** On settings pages every group of rows sits under
  a `PropertyLabel`, as on Account Details. A block with no label reads as
  part of the one above.

## Matching the app

- **Find the sibling that already does this.** Settings pages use
  `Properties`, `PropertyLabel`, `Property`, `Row`, `KeyValue` and
  `ButtonRow` from `src/client/components/Properties`. A hand-made input or
  row next to them looks off even when it is close.
- **Type scale.** The app uses 10, 12, 14, 16 and 20px. `.smallText` (12px,
  `--textMuted`) is the shared secondary text. Numbers with the same role get
  the same size; a word after a number ("rolled over") can step down to 10px.
  Changing one size on a card usually means checking its neighbours.
- **Colours** come from `src/client/components/App/variables.css`; chart
  series from `colors` in `src/client/lib/color.ts`, in order.
- **Rows vs buttons.** App buttons have a fixed 24px height, so a button used
  as a row looks thinner than the rows around it. A disabled button used as a
  status message is an anti-pattern; make it a row or text.

## Space and size

- **Even spacing.** Space above and below a bar or chart should match; look at
  the crop, not the code.
- **Touch targets** at least 44px tall; rows that open something are whole-row
  targets.
- **Narrow screens.** At 320px, names truncate with an ellipsis instead of
  wrapping; amounts and short labels never shrink (`flex-shrink: 0`,
  `white-space: nowrap`). Chart axis labels must not collide; thin them or
  shorten them ("Jan 26").
- **Wide screens** show pages as side-by-side panes from 768px (two panes;
  three from 1280px, see `getPaneCount` in `src/client/lib/hooks/paneStack.ts`).
  Each pane is about 400px, so a pane is close to a phone. Check the pane title
  names the right thing and nothing stretches.

## Affordances

- **Hover** on everything that opens something, behind `@media (hover: hover)`
  so phones don't keep the last tapped row lit.
- **Handles and chrome that crowd content.** Reorder handles next to an amount
  made the row awkward; a long press to lift the row removed them. A quick
  swipe must still scroll and a tap must still open.
- **Edit affordance placement.** An edit button beside the title took space and
  broke alignment; a row on the summary card ("Edit Budget") fit the pattern.

## Charts

General rules:

- One y-axis per chart; two measures of different scale get two charts.
- Colour follows the entity, never its rank: take series colours in order
  from `colors` in `src/client/lib/color.ts`, as the Accounts donut and the
  budget capacity chart do, and keep a series' colour when a filter hides
  others.
- Thin marks, recessive grid and axes, a legend once there are two or more
  series, and numbers in the text colours rather than the series colour.

In this app:

- No gaps of background between stacked areas: draw each down to the baseline,
  top layer first.
- Data stays off the axis-label area; grid lines may cross it.
- Know exactly what each mark plots. The capacity chart stacked section totals
  while the budget's own total was set by hand and differed; the fix was a
  "Budget total" line with a key, not another area.
- One y-axis, starting at zero, so steps keep their size.
- A cursor or selection driven by the chart must be keyboard operable and must
  not steal a vertical scroll from a finger.

## Behaviour that looks like a visual problem

- **Is it a bug or the data?** A chart that "drew $4,000 for a $2,000 budget"
  was right: the sections added up to $4,000. Check the mock rows (or the
  user's data) before calling something broken.
- **Focus and changing targets.** When a control moves what a focused input
  edits (a month cursor, a selection), the input must not write its old value
  into the new target on blur. Press the chart while an amount is focused and
  watch the stored value.
- **Try mouse and touch.** Use `drag` and `longPress` in `shoot.cjs`, and watch
  the page's own scroll position too.
- **Console errors** printed by `shoot.cjs` are findings.

## Edge cases to shoot

Empty state, a long name, unlimited (no amounts), income (signs flip:
"gained"), roll-over, a single period, many rows, and old links to pages that
were merged away (they should land on the new page with the right row in
view).
