/**
 * Where a conformance run points: the server binary it starts, and the
 * hoie-database server it makes its databases on. Everything is read from
 * the environment.
 */
import path from "node:path";

export const REPO_ROOT = path.resolve(import.meta.dir, "..", "..");

/** The command that starts the server under test, run from the repository root. */
export const serverCommand = (): string[] => {
  const explicit = process.env.CONFORMANCE_SERVER_BIN;
  return [explicit ? path.resolve(REPO_ROOT, explicit) : path.join(REPO_ROOT, "target", "debug", "budget-server")];
};

/** The directory the server serves the client from. */
export const CLIENT_DIR = path.join(REPO_ROOT, "src", "client");

/**
 * The hoie-database server the run makes a database on for each server it
 * starts: an administrator's URL, which names no database
 * (`database://:<admin password>@<host>:<port>`).
 */
export const DATABASE_URL = process.env.CONFORMANCE_DATABASE_URL || "database://:admin@127.0.0.1:5454";

/** Echo the server's output while tests run. */
export const VERBOSE = process.env.CONFORMANCE_VERBOSE === "1";

/** Set by `run.ts --update-schema`: `tests/schema.test.ts` writes `fixtures/schema.json` from this run. */
export const UPDATE_SCHEMA = process.env.CONFORMANCE_UPDATE_SCHEMA === "1";

export const ADMIN_PASSWORD = "conformance-admin-pw";
export const DEMO_PASSWORD = "conformance-demo-pw";
export const HOST_NAME = "budget.example.test";
