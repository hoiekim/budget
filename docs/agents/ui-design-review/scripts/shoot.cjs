// Screenshots of the running app, driven by a JSON spec.
//
//   NODE_PATH=$(npm root -g) node shoot.cjs spec.json
//
// Each flow opens a fresh browser context (fresh IndexedDB) at one viewport and
// runs its steps in order; a "shot" step saves a PNG. Widths under 768 get a
// phone context (touch, mobile viewport). Page errors and console errors are
// printed, so read the output as well as the pictures.
//
// {
//   "base": "http://localhost:3100",
//   "out": "/abs/path/img",
//   "flows": [
//     {
//       "width": 390, "height": 844, "scale": 2, "start": "/budgets",
//       "steps": [
//         { "waitFor": ".BudgetsPage .LabeledBar" },
//         { "shot": "before-01-budgets", "fullPage": true },
//         { "click": ".BudgetsPage .LabeledBar", "text": "Living Expenses" },
//         { "waitFor": ".BudgetDetailPage" },
//         { "goto": "/budget-config", "keepParams": ["budget_id"] },
//         { "shot": "before-02-config-capacity", "clip": ".CapacityProperties" }
//       ]
//     }
//   ]
// }
//
// Steps (one action key each; "text" narrows a selector to elements holding
// that text, "nth" picks one match, default the first):
//   waitFor: selector           wait (up to 20 s) until it is visible; other
//                               steps give up after 10 s
//   wait: ms                    pause
//   click / tap / hover: sel    pointer actions (tap needs a phone width)
//   longPress: sel, "ms"        hold a finger down (CDP touch), default 650 ms
//   drag: sel, "dx", "dy"       press, move in 10 steps, release (mouse)
//   fill: sel, "value"          type into an input
//   press: key                  keyboard key, e.g. "Escape", "ArrowRight"
//   goto: path, "keepParams"    navigate; keepParams copies query params
//                               from the current URL
//   scrollTo: sel               scroll an element into view
//   eval: "js expression"       run in the page; the result is printed
//   log: "label"                print the current URL
//   shot: name, "fullPage" | "clip": sel, "wait": ms (default 600)
const { chromium } = require("playwright");
const fs = require("fs");
const path = require("path");

const spec = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const base = (spec.base || "http://localhost:3000").replace(/\/$/, "");
const out = spec.out || "shots";
fs.mkdirSync(out, { recursive: true });

const pick = (page, step, key) => {
  let loc = page.locator(step[key], step.text ? { hasText: step.text } : undefined);
  return step.nth != null ? loc.nth(step.nth) : loc.first();
};

const run = async (browser, flow, fi) => {
  const width = flow.width || 390;
  const phone = flow.mobile ?? width < 768;
  const ctx = await browser.newContext({
    viewport: { width, height: flow.height || 844 },
    deviceScaleFactor: flow.scale || 1,
    isMobile: phone,
    hasTouch: phone,
  });
  const page = await ctx.newPage();
  const tag = `[flow ${fi} @${width}]`;
  page.on("pageerror", (e) => console.log(tag, "pageerror:", e.message));
  // The dev server has no sw.js, so the service worker's failure is noise.
  const noise = /ServiceWorker|unsupported MIME type/;
  page.on("console", (m) => {
    if (m.type() === "error" && !noise.test(m.text())) {
      const where = m.text().startsWith("Failed to load") ? ` ${m.location().url}` : "";
      console.log(tag, "console.error:", m.text().slice(0, 300) + where);
    }
  });
  page.setDefaultTimeout(10000);
  await page.goto(base + (flow.start || "/"));
  for (const [si, step] of (flow.steps || []).entries()) {
    const where = `${tag} step ${si}`;
    try {
      // "shot" comes first: its "wait" option must not read as a wait step.
      if (step.shot) {
        await page.waitForTimeout(step.wait ?? 600);
        const file = path.join(out, step.shot.endsWith(".png") ? step.shot : `${step.shot}.png`);
        if (step.clip) await pick(page, step, "clip").screenshot({ path: file });
        else await page.screenshot({ path: file, fullPage: !!step.fullPage });
        console.log(where, "saved", file);
      } else if (step.waitFor) await pick(page, step, "waitFor").waitFor({ timeout: 20000 });
      else if (step.wait) await page.waitForTimeout(step.wait);
      else if (step.click) await pick(page, step, "click").click();
      else if (step.tap) await pick(page, step, "tap").tap();
      else if (step.hover) await pick(page, step, "hover").hover();
      else if (step.fill) await pick(page, step, "fill").fill(String(step.value ?? ""));
      else if (step.press) await page.keyboard.press(step.press);
      else if (step.scrollTo) await pick(page, step, "scrollTo").scrollIntoViewIfNeeded();
      else if (step.longPress) {
        const box = await pick(page, step, "longPress").boundingBox();
        const cdp = await ctx.newCDPSession(page);
        const point = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
        await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [point] });
        await page.waitForTimeout(step.ms || 650);
        await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
      } else if (step.drag) {
        const box = await pick(page, step, "drag").boundingBox();
        const x = box.x + box.width / 2;
        const y = box.y + box.height / 2;
        await page.mouse.move(x, y);
        await page.mouse.down();
        for (let i = 1; i <= 10; i++) {
          await page.mouse.move(x + ((step.dx || 0) * i) / 10, y + ((step.dy || 0) * i) / 10);
          await page.waitForTimeout(20);
        }
        await page.mouse.up();
      } else if (step.goto) {
        const url = new URL(base + step.goto);
        const here = new URL(page.url());
        for (const key of step.keepParams || []) {
          const value = here.searchParams.get(key);
          if (value != null) url.searchParams.set(key, value);
        }
        await page.goto(url.toString());
      } else if (step.eval) {
        console.log(where, "eval:", JSON.stringify(await page.evaluate(step.eval)));
      } else if (step.log) {
        console.log(where, step.log, page.url());
      } else {
        console.log(where, "unknown step", JSON.stringify(step));
      }
    } catch (e) {
      console.log(where, "FAILED", JSON.stringify(step), "-", e.message.split("\n")[0]);
      if (!flow.keepGoing) break;
    }
  }
  await ctx.close();
};

(async () => {
  const browser = await chromium.launch();
  try {
    for (const [fi, flow] of spec.flows.entries()) await run(browser, flow, fi);
  } finally {
    await browser.close();
  }
})();
