/**
 * A record of every request a test file made and every upstream call the
 * server made in answer, written per test file when each of its servers
 * stops. `conformance/fixtures.ts` compares it with the file's fixture under
 * `fixtures/transcripts/`: the answers the server gave last time anyone
 * looked, so a difference shows even in fields no assertion looks at.
 *
 * What is written is already normalized (`normalize.ts`): values a run
 * generates, and the ports and address of the machine it runs on, are masked, and dates
 * are kept with the day they were recorded on, which `fixtures.ts` reads
 * them against.
 */
import fs from "node:fs";
import path from "node:path";
import { TRANSCRIPT_DIR } from "./config";
import { normalizeTranscript, type Transcript } from "./normalize";

export interface HttpRecord {
  kind: "http";
  /** Position among this file's requests, in the order they were sent. */
  seq: number;
  /** Which started server of the file answered, in start order. */
  stack: number;
  method: string;
  path: string;
  status: number;
  headers: Record<string, string | string[]>;
  body: unknown;
  /** Milliseconds since the epoch when it was sent: the day its dates are read against. */
  at: number;
}

export interface UpstreamRecord {
  kind: "upstream";
  stack: number;
  host: string;
  method: string;
  path: string;
  search: string;
  body: unknown;
  /** Set on calls that arrived in an `unordered` window: their order is not compared. */
  unordered?: number;
  /** Milliseconds since the epoch when it arrived. */
  at: number;
}

export type TranscriptRecord = HttpRecord | UpstreamRecord;

const files = new Map<string, TranscriptRecord[]>();
const sequences = new Map<string, number>();

/** The test file a call came from, from the stack; transcripts are grouped by it. */
export const callerTestFile = (): string => {
  const stack = new Error().stack ?? "";
  const match = /\/conformance\/tests\/([^\s:)]+\.test\.ts)/.exec(stack);
  return match ? match[1] : "unknown";
};

export const nextSeq = (file: string): number => {
  const seq = sequences.get(file) ?? 0;
  sequences.set(file, seq + 1);
  return seq;
};

export const record = (file: string, entry: TranscriptRecord): void => {
  const list = files.get(file) ?? [];
  list.push(entry);
  files.set(file, list);
};

/** Where the transcript of test file `file` is written. */
export const transcriptPath = (file: string): string => path.join(TRANSCRIPT_DIR, `${file.replace(/\//g, "__")}.json`);

/** The bytes a transcript is stored as, here and as a fixture: two-space JSON and a final newline. */
export const serialize = (transcript: Transcript): string => `${JSON.stringify(transcript, null, 2)}\n`;

/**
 * Writes what `file` recorded so far, normalized. Called as each of its
 * servers stops, so a file that recorded nothing still leaves an (empty)
 * transcript behind, which tells `fixtures.ts` the file ran.
 */
export const flush = (file: string): void => {
  const out = transcriptPath(file);
  fs.mkdirSync(path.dirname(out), { recursive: true });
  fs.writeFileSync(out, serialize(normalizeTranscript(files.get(file) ?? [])));
};
