/**
 * Starting a server that is expected to refuse to start: a setting it reads
 * at boot is wrong. `startStack` is for servers that come up; this runs the
 * same command with the given environment, waits for the process to exit,
 * and hands back its exit code and everything it printed.
 */
import { REPO_ROOT, VERBOSE, serverCommand } from "./config";
import { databaseUrl } from "./database";
import { parseLogLine } from "./log";
import { serverPort } from "./ports";

export interface FailedStart {
  exitCode: number;
  /** Standard output and standard error together, as printed. */
  output: string;
  /** `output` with each line read as a log entry (`LogEntry.text`): the message, its context and its error's message. */
  text: string;
}

/**
 * Runs the server under test with `env` over a minimal environment and
 * resolves once it has exited. Throws if it is still running after
 * `timeoutMs`: it started after all, or hung.
 *
 * The database named is one that does not exist, on the run's database
 * server, with a password nothing has: a server that wrongly gets past its
 * settings cannot touch anything.
 */
export const startExpectingFailure = async (
  env: Record<string, string | undefined>,
  { timeoutMs = 30_000 } = {},
): Promise<FailedStart> => {
  const full: Record<string, string | undefined> = {
    PATH: process.env.PATH,
    HOME: process.env.HOME,
    TZ: process.env.TZ ?? "UTC",
    PORT: String(await serverPort()),
    DATABASE_URL: databaseUrl("conformance_never_created", "conformance-no-such-password"),
    LOG_LEVEL: "info",
    ...env,
  };
  const cleaned: Record<string, string> = {};
  for (const [key, value] of Object.entries(full)) if (value !== undefined) cleaned[key] = value;

  const child = Bun.spawn({ cmd: serverCommand(), cwd: REPO_ROOT, env: cleaned, stdout: "pipe", stderr: "pipe", stdin: "ignore" });
  const output = Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text()]);
  const timer = setTimeout(() => child.kill("SIGKILL"), timeoutMs);
  const exitCode = await child.exited;
  clearTimeout(timer);
  const [out, err] = await output;
  const printed = out + err;
  if (VERBOSE) console.log(`[expected not to start]\n${printed}`);
  if (child.signalCode !== null) {
    throw new Error(`the server did not exit within ${timeoutMs} ms; it printed:\n${printed}`);
  }
  const text = printed
    .split("\n")
    .map((line) => parseLogLine(line).text)
    .join("\n");
  return { exitCode, output: printed, text };
};
