# The design artifact

One page that shows the user what changed, with the app's own screenshots,
and answers every point of their feedback. It is the deliverable they review,
so it leads with results and pictures, not process.

## Build it

1. Copy `assets/artifact-template.html` to `<scratch>/artifact/index.html`
   and put pictures in `<scratch>/artifact/img/`. Replace every `TODO`;
   delete sections the job doesn't need and their links in `nav.scroll`.
2. Name pictures `before-NN-<what>.png` and `after-NN-<what>.png`, with the same
   `NN` for the same view, so a before and its after pair up. Take them at
   scale 2. Phone shots are 390 wide; add 320 shots where narrow screens were
   part of the problem; wide shots are 1280×800.
3. Keep the before shots from the first look (taken before any code changed).
   If you need a before you didn't take, shoot it from a worktree of
   `origin/main` against the same mock data, never from memory.
4. Pick the frame for each shot:
   - `.phone .screen` shows the top 390×700 of a shot: good for the hero and
     for page tops.
   - `.phone .screen.scrolls` shows a full-page shot in a scrolling frame.
   - `.closeup` is for an element crop (`clip` in `shoot.cjs`): a card, a
     chart, one row at 320px.
   - `.wide` or a `.gal > article.wide` card for wide-screen panes.
5. Every picture is a `button.shot` with `data-src`, so it opens full size.
   Alt text says what is in the picture ("Budgets at 320px: a long name ends in
   an ellipsis beside $650"), captions say what to look at.

## What goes in it, in this order

- **Header**: what the pages are now in one line, two or three sentences on
  the result, the page flow as pills, and a note on where the work lives and
  where the screenshots come from (mock API, sample data, date, width). Three
  phones with the after shots.
- **Feedback rounds**, newest first, directly under the nav (none in the first
  version). Each point of the user's message gets an item: `.ask` holds their
  point, quoted or closely paraphrased; the bold lead is the answer ("Done.",
  "Gone.", "Not changed, and why."). Then the evidence: a closeup or two.
  If they sent a screenshot of something, check first whether it shows the app
  or a sketch in the artifact, and say which.
- **One section per page**: before and after phones side by side with a list of
  changes. Each change names the size, component or class it uses, so it can
  be checked.
- **Walkthrough** (when the change has steps): one gallery card per step of a
  real task on a phone. A native `confirm()` can't be screenshotted; draw it
  as a `.dialogcard` with its real text.
- **Options** (when the user asked for options, or a choice has a real
  trade-off): two or three sketches built in HTML from one data array, so
  they show the same rows; the built one marked `.chosen`; a recommendation
  with numbered reasons and one line on when another option wins. Keep
  options the user hasn't decided on until they do.
- **Questions I answered myself**: each open choice in the request, the answer
  that was built and why. Mark with `.open` (shown as "Your call") the ones
  that change what the user gets and that they may want to decide.
- **Checks**: test counts and gates that passed, and plainly what was not
  checked (the real server, a browser, a device).

## Look at it before you share it

Shoot the artifact itself with `shoot.cjs` at 390 and 1280 (base
`file://<scratch>/artifact`, start `/index.html`, full page) and read the
pictures: missing images, overflowing text, a frame cropping the part that
matters.

## Hand it over

The page is self-contained: `index.html` and its `img/` folder, no build step
and no outside scripts, so any of these works.

- **Without a publishing tool** (a local clone, most CLIs): give the user the
  path to `<scratch>/artifact/index.html` to open in a browser, or zip the
  folder if they need to send it on. Put each later round into the same
  folder, so the one page always shows the latest state.
- **With a page-publishing tool** (in Claude, the artifacts server's
  `publish_files`): read that server's own guide before the first publish in a
  session. Create the page once with `index.html` and one `img/<name>.png` per
  picture, and update that same page each later round with the new
  `index.html` and only new or changed pictures. Tell the user you created or
  updated it and give its link; don't say it was published, since it starts
  private to them.
- Either way, keep the hero and page sections showing the latest state, with
  old feedback rounds below the new one.
- Screenshots come from the mock data only. Never put the user's real
  accounts or transactions in the page.
