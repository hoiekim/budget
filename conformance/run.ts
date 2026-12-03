/**
 * Builds the server, runs the conformance suite against it, and compares what
 * it answered with the committed fixtures (`fixtures.ts`).
 *
 *   bun conformance/run.ts                      # every test file
 *   bun conformance/run.ts tests/login.test.ts  # some files (any `bun test` argument passes through)
 *   bun conformance/run.ts --tz America/Los_Angeles
 *   bun conformance/run.ts --release            # the optimized build
 *   bun conformance/run.ts --update-fixtures    # write the fixtures from this run instead
 *   bun conformance/run.ts --no-compare         # the tests only
 *
 * Fixtures are per time zone where the answers differ by zone (`fixtures.ts`):
 * `--update-fixtures` writes the ones for the zone it runs in, so a change
 * that reaches them is written in each zone CI runs (another zone's only while
 * its date is UTC's):
 *
 *   bun conformance/run.ts --update-fixtures && bun conformance/run.ts --tz America/Los_Angeles --update-fixtures
 *
 * Needs a reachable Postgres whose user may create databases
 * (CONFORMANCE_PG_HOST / _PORT / _USER / _PASSWORD; default
 * postgres:postgres@127.0.0.1:5432) and the `openssl` command.
 */
import fs from "node:fs";
import path from "node:path";
import { compareWithFixtures, DEFAULT_ZONE, transcriptsOfRun, updateFixtures, zoneDayRefusal } from "./fixtures";
import { ensureCerts } from "./harness/certs";
import { REPO_ROOT, TRANSCRIPT_DIR } from "./harness/config";

const args = process.argv.slice(2);
const take = (flag: string): string | undefined => {
  const at = args.indexOf(flag);
  if (at === -1) return undefined;
  const [, value] = args.splice(at, 2);
  return value;
};
const has = (flag: string): boolean => {
  const at = args.indexOf(flag);
  if (at === -1) return false;
  args.splice(at, 1);
  return true;
};

const tz = take("--tz") ?? process.env.TZ ?? "UTC";
const release = has("--release");
const update = has("--update-fixtures");
const skipCompare = has("--no-compare");

// A run of some of a file's tests leaves part of its transcript: it can be neither compared nor written.
const filtersTests = args.some((arg) => arg === "-t" || arg.startsWith("--test-name-pattern") || arg === "--only");
if (update && filtersTests) {
  console.error("--update-fixtures writes whole files' fixtures: run it without a test name filter");
  process.exit(2);
}
// Another zone's fixtures are written only while its date is UTC's (`fixtures.ts`): say so now, not after the run.
if (update && tz !== DEFAULT_ZONE) {
  const now = new Date();
  const day = { local: now.toLocaleDateString("en-CA", { timeZone: tz }), utc: now.toISOString().slice(0, 10) };
  if (day.local !== day.utc) {
    console.error(`--update-fixtures in ${tz} would write nothing: ${zoneDayRefusal(tz, day, "is")}`);
    process.exit(2);
  }
}
// Without a path or name filter, every test file runs.
const everyFile = !args.some((arg) => !arg.startsWith("-"));

const run = async (cmd: string[], cwd: string, env: Record<string, string | undefined>): Promise<{ code: number; output: string }> => {
  const child = Bun.spawn({ cmd, cwd, env: { ...process.env, ...env }, stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  return { code, output: out + err };
};

const serverBinary = process.env.CONFORMANCE_SERVER_BIN ?? path.join("target", release ? "release" : "debug", "budget-server");
if (!process.env.CONFORMANCE_SERVER_BIN) {
  console.log(`Building the server (${release ? "release" : "debug"})…`);
  const build = Bun.spawn({
    cmd: ["cargo", "build", "--bin", "budget-server", ...(release ? ["--release"] : [])],
    cwd: REPO_ROOT,
    stdout: "inherit",
    stderr: "inherit",
  });
  if ((await build.exited) !== 0) process.exit(1);
}

// Test paths are given relative to the repository root or to conformance/.
const testArgs = args.map((arg) => (arg.endsWith(".ts") ? arg.replace(/^conformance\//, "") : arg));

// Tests start, restart and wait on real server processes, which can take
// longer than bun's default of 5 seconds on a slow machine. bunfig.toml cannot
// raise it (`bun test` does not read a timeout there), so it goes on the
// command line.
const TEST_TIMEOUT_MS = "30000";

// Made here, once, before the tests start.
ensureCerts();

// What this run leaves is all that is compared: an earlier run's transcripts go first.
fs.rmSync(TRANSCRIPT_DIR, { recursive: true, force: true });

console.log(`Running the conformance suite (TZ=${tz})…`);
// `--isolate` gives each test file a fresh module registry. The seed helpers
// number the rows they create (`tx-1`, `acc-2`, …) with module-level
// counters, and the fixtures hold those ids: without it the numbers depend on
// which files ran before, which is directory-listing order and differs
// between machines, and on whether the whole suite ran.
const { code, output } = await run(["bun", "test", "--isolate", "--timeout", TEST_TIMEOUT_MS, ...testArgs], path.join(REPO_ROOT, "conformance"), {
  CONFORMANCE_SERVER_BIN: serverBinary,
  CONFORMANCE_TRANSCRIPT_DIR: TRANSCRIPT_DIR,
  // Also has `schema.test.ts` write `fixtures/schema.json`.
  CONFORMANCE_UPDATE_FIXTURES: update ? "1" : undefined,
  TZ: tz,
});

// Passing tests are noise at this size; failures and the summary are not.
const lines = output.split("\n").filter((line) => !line.startsWith("(pass)"));
console.log(lines.join("\n").trim());
let failed = code !== 0;

const files = transcriptsOfRun();
if (update) {
  console.log("\n──────── fixtures ────────");
  if (failed) {
    console.log("Not written: the tests failed, so this run's answers are not ones to keep.");
  } else {
    const { written, removed, notes, refused } = updateFixtures(files, { everyFile, zone: tz });
    for (const file of written) console.log(`  wrote   ${file}`);
    for (const file of removed) console.log(`  removed ${file}`);
    for (const note of notes) console.log(`  note:   ${note}`);
    if (refused) {
      failed = true;
      console.log(refused);
    } else if (written.length + removed.length === 0) console.log("The fixtures already hold this run's answers.");
    else console.log(`${written.length} written, ${removed.length} removed. Review the diff: it is a change in what the server answers.`);
  }
} else if (filtersTests) {
  console.log("\nNot compared with the fixtures: a test name filter runs part of a file.");
} else if (!skipCompare) {
  console.log("\n──────── fixtures ────────");
  const { compared, problems } = compareWithFixtures(files, { everyFile, zone: tz });
  if (problems.length > 0) {
    failed = true;
    console.log(`The server answered differently from the fixtures in ${problems.length} place(s):\n`);
    for (const problem of problems) console.log(`  ${problem}\n`);
    console.log("If the change is meant, write the fixtures again with --update-fixtures and commit them with it.");
  } else {
    console.log(`Transcripts match the fixtures across ${compared} test file(s).`);
  }
}

process.exit(failed ? 1 : 0);
