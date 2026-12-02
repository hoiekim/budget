/**
 * Where a conformance run points: the server binary it starts, and the
 * Postgres instance it makes its databases in. Everything is read from the
 * environment.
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

export const POSTGRES = {
  host: process.env.CONFORMANCE_PG_HOST || "127.0.0.1",
  port: Number(process.env.CONFORMANCE_PG_PORT || 5432),
  user: process.env.CONFORMANCE_PG_USER || "postgres",
  password: process.env.CONFORMANCE_PG_PASSWORD || "postgres",
};

/** Echo the server's output while tests run. */
export const VERBOSE = process.env.CONFORMANCE_VERBOSE === "1";

/** Where a run writes its transcripts, one file per test file. */
export const TRANSCRIPT_DIR = process.env.CONFORMANCE_TRANSCRIPT_DIR
  ? path.resolve(process.env.CONFORMANCE_TRANSCRIPT_DIR)
  : path.join(REPO_ROOT, "conformance", ".transcripts");

/** The committed answers runs are compared with (`fixtures/transcripts/`) and the schema (`fixtures/schema.json`). */
export const FIXTURE_DIR = path.join(REPO_ROOT, "conformance", "fixtures");

/** Set by `run.ts --update-fixtures`: the fixtures are written from this run instead of compared with it. */
export const UPDATE_FIXTURES = process.env.CONFORMANCE_UPDATE_FIXTURES === "1";

export const ADMIN_PASSWORD = "conformance-admin-pw";
export const DEMO_PASSWORD = "conformance-demo-pw";
export const HOST_NAME = "budget.example.test";
