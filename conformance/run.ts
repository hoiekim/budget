/**
 * Builds the server and runs the conformance suite against it.
 *
 *   bun conformance/run.ts                      # every test file
 *   bun conformance/run.ts tests/login.test.ts  # some files (any `bun test` argument passes through)
 *   bun conformance/run.ts --tz America/Los_Angeles
 *   bun conformance/run.ts --release            # the optimized build
 *   bun conformance/run.ts --update-schema      # also write fixtures/schema.json from this run
 *
 * Needs a reachable Postgres whose user may create databases
 * (CONFORMANCE_PG_HOST / _PORT / _USER / _PASSWORD; default
 * postgres:postgres@127.0.0.1:5432) and the `openssl` command.
 */
import path from "node:path";
import { ensureCerts } from "./harness/certs";
import { REPO_ROOT } from "./harness/config";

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
const updateSchema = has("--update-schema");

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

console.log(`Running the conformance suite (TZ=${tz})…`);
const { code, output } = await run(["bun", "test", "--timeout", TEST_TIMEOUT_MS, ...testArgs], path.join(REPO_ROOT, "conformance"), {
  CONFORMANCE_SERVER_BIN: serverBinary,
  // Has `schema.test.ts` write `fixtures/schema.json`.
  CONFORMANCE_UPDATE_SCHEMA: updateSchema ? "1" : undefined,
  TZ: tz,
});

// Passing tests are noise at this size; failures and the summary are not.
const lines = output.split("\n").filter((line) => !line.startsWith("(pass)"));
console.log(lines.join("\n").trim());

process.exit(code === 0 ? 0 : 1);
