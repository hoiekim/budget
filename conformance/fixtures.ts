/**
 * Compares the transcripts a conformance run left behind with the committed
 * fixtures, `fixtures/transcripts/<test file>.json`: every request a test
 * made, everything the server answered, and every call it made upstream, as
 * the server answered when the fixture was written. A difference is a change
 * in what the server does, including in fields no test asserts on.
 *
 *   bun conformance/fixtures.ts           # every transcript the last run left
 *   bun conformance/fixtures.ts login     # only files whose name contains "login"
 *
 * `run.ts` runs it after the tests, and with `--update-fixtures` writes the
 * fixtures from the run instead.
 *
 * Dates are compared knowing the day each side was recorded on (a
 * transcript's `day`). A date in this run's answer matches the fixture's when
 * it is the same, or the fixture's moved by as many days, months or years as
 * lie between the two days, in the run's time zone or in UTC: the same answer
 * to a question asked on another day. On the day a fixture was written that
 * leaves only equality.
 *
 * A few answers differ by time zone: the server reads dates in its local
 * time. Where a test file's answers in a zone CI runs differ from its UTC
 * fixture, that zone has its own fixture for it, under
 * `fixtures/transcripts/zones/<zone>/`.
 */
import fs from "node:fs";
import path from "node:path";
import { FIXTURE_DIR, REPO_ROOT, TRANSCRIPT_DIR } from "./harness/config";
import { DATE_TOKEN, withoutDates, type Day, type Exchange, type Transcript, type UpstreamCall } from "./harness/normalize";
import { serialize } from "./harness/transcript";

export const TRANSCRIPT_FIXTURE_DIR = path.join(FIXTURE_DIR, "transcripts");
const ZONE_FIXTURE_DIR = path.join(TRANSCRIPT_FIXTURE_DIR, "zones");
const TEST_DIR = path.join(REPO_ROOT, "conformance", "tests");
/** The zone the fixtures under `fixtures/transcripts/` itself were recorded in. */
export const DEFAULT_ZONE = "UTC";

const jsonFiles = (dir: string): string[] => {
  try {
    return fs.readdirSync(dir).filter((file) => file.endsWith(".json")).sort();
  } catch {
    return [];
  }
};

/** The test files, as their transcripts and fixtures are named: `login.test.ts.json`. */
const testFiles = (): string[] =>
  fs
    .readdirSync(TEST_DIR)
    .filter((file) => file.endsWith(".test.ts"))
    .map((file) => `${file}.json`)
    .sort();

const fixtureDir = (zone: string) => (zone === DEFAULT_ZONE ? TRANSCRIPT_FIXTURE_DIR : path.join(ZONE_FIXTURE_DIR, zone));

/** The zones with fixtures of their own. */
const fixtureZones = (): string[] => {
  const zones: string[] = [];
  const walk = (dir: string) => {
    if (!fs.existsSync(dir)) return;
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const full = path.join(dir, entry.name);
      if (jsonFiles(full).length > 0) zones.push(path.relative(ZONE_FIXTURE_DIR, full));
      walk(full);
    }
  };
  walk(ZONE_FIXTURE_DIR);
  return zones.sort();
};

const shown = (file: string) => path.relative(REPO_ROOT, file);

const read = (file: string): Transcript => JSON.parse(fs.readFileSync(file, "utf8"));

// ---------------------------------------------------------------------------
// Dates, read against the day
// ---------------------------------------------------------------------------

/** How far apart two days are, in the run's zone and in UTC. */
interface Shift {
  days: number[];
  months: number[];
  years: number[];
}

const NO_SHIFT: Shift = { days: [], months: [], years: [] };

const parseDay = (day: string): [number, number, number] => day.split("-").map(Number) as [number, number, number];
const daysBetween = (a: string, b: string) => Math.round((Date.parse(`${b}T00:00:00Z`) - Date.parse(`${a}T00:00:00Z`)) / 86_400_000);
const monthsBetween = (a: string, b: string) => {
  const [[ya, ma], [yb, mb]] = [parseDay(a), parseDay(b)];
  return (yb - ya) * 12 + (mb - ma);
};
const nonZero = (values: number[]) => [...new Set(values)].filter((value) => value !== 0);

const shiftBetween = (from: Day | undefined, to: Day | undefined): Shift => {
  if (!from || !to) return NO_SHIFT;
  return {
    days: nonZero([daysBetween(from.local, to.local), daysBetween(from.utc, to.utc)]),
    months: nonZero([monthsBetween(from.local, to.local), monthsBetween(from.utc, to.utc)]),
    years: nonZero([parseDay(to.local)[0] - parseDay(from.local)[0], parseDay(to.utc)[0] - parseDay(from.utc)[0]]),
  };
};

const isShifted = (shift: Shift) => shift.days.length + shift.months.length + shift.years.length > 0;

/** A date as days since the epoch. */
const epochDay = (y: number, m: number, d: number) => Math.round(Date.UTC(y, m - 1, d) / 86_400_000);
const lastDayOf = (y: number, m: number) => new Date(Date.UTC(y, m, 0)).getUTCDate();

/**
 * The days `[y, m, d]` can become `months` later: the same day of the month
 * (or the month's last, where it has fewer days), and for a month's last day
 * also the later month's last.
 */
const monthsLater = ([y, m, d]: [number, number, number], months: number): number[] => {
  const index = y * 12 + (m - 1) + months;
  const [ny, nm] = [Math.floor(index / 12), (index % 12) + 1];
  const last = lastDayOf(ny, nm);
  return [epochDay(ny, nm, Math.min(d, last)), ...(d === lastDayOf(y, m) ? [epochDay(ny, nm, last)] : [])];
};

interface DateToken {
  /** How it is written: `<epoch-s:day N>`, `2026-12-02`, `20261202`, `2026-12`, `2026`. */
  form: "epoch" | "dashed" | "squashed" | "month" | "year";
  text: string;
  /** Days since the epoch, for a day; months since year 0, for a month; the year, for a year. */
  value: number;
  ymd: [number, number, number];
}

const tokensOf = (text: string): DateToken[] =>
  [...text.matchAll(DATE_TOKEN)].map((match): DateToken => {
    const [whole, epoch, y1, m1, d1, y2, m2, d2, y3, m3, y4] = match;
    if (epoch !== undefined) {
      const date = new Date(Number(epoch) * 86_400_000);
      return { form: "epoch", text: whole, value: Number(epoch), ymd: [date.getUTCFullYear(), date.getUTCMonth() + 1, date.getUTCDate()] };
    }
    const [y, m, d] = (y1 ? [y1, m1, d1] : [y2, m2, d2]).map(Number);
    if (y1 !== undefined) return { form: "dashed", text: whole, value: epochDay(y, m, d), ymd: [y, m, d] };
    if (y2 !== undefined) return { form: "squashed", text: whole, value: epochDay(y, m, d), ymd: [y, m, d] };
    if (y3 !== undefined) return { form: "month", text: whole, value: Number(y3) * 12 + Number(m3) - 1, ymd: [Number(y3), Number(m3), 1] };
    return { form: "year", text: whole, value: Number(y4), ymd: [Number(y4), 1, 1] };
  });

/** Whether `run` is the date `fixture` holds, written the same way, moved by `shift`. */
const shiftedToken = (fixture: DateToken, run: DateToken, shift: Shift): boolean => {
  if (fixture.form !== run.form) return false;
  const { form, value, ymd } = fixture;
  const months = [...shift.months, ...shift.years.map((years) => years * 12)];
  if (form === "year") return shift.years.some((years) => value + years === run.value);
  if (form === "month") return months.some((n) => value + n === run.value);
  return shift.days.some((days) => value + days === run.value) || months.some((n) => monthsLater(ymd, n).includes(run.value));
};

const sameString = (fixture: string, run: string, shift: Shift): boolean => {
  if (fixture === run) return true;
  if (!isShifted(shift) || withoutDates(fixture) !== withoutDates(run)) return false;
  const [a, b] = [tokensOf(fixture), tokensOf(run)];
  return a.length === b.length && a.every((token, i) => token.text === b[i].text || shiftedToken(token, b[i], shift));
};

const isYear = (value: number) => Number.isInteger(value) && value >= 1900 && value < 2200;

/** Whether `run` is `fixture`, up to dates moved by `shift`. */
const sameValue = (fixture: unknown, run: unknown, shift: Shift): boolean => {
  if (fixture === run) return true;
  if (typeof fixture === "string" && typeof run === "string") return sameString(fixture, run, shift);
  if (typeof fixture === "number" && typeof run === "number") return isYear(fixture) && isYear(run) && shift.years.includes(run - fixture);
  if (typeof fixture !== "object" || typeof run !== "object" || fixture === null || run === null) return false;
  if (Array.isArray(fixture) !== Array.isArray(run)) return false;
  if (Array.isArray(fixture)) return sameArray(fixture, run as unknown[], shift);
  const [a, b] = [fixture as Record<string, unknown>, run as Record<string, unknown>];
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every((key) => key in b && sameValue(a[key], b[key], shift));
};

/**
 * Arrays of objects are sorted (`normalize.ts`), first by what they hold
 * besides dates: rows alike but for a date can sit in either order once the
 * day moves, so they are matched among themselves.
 */
const sameArray = (fixture: unknown[], run: unknown[], shift: Shift): boolean => {
  if (fixture.length !== run.length) return false;
  const unmatched = fixture.flatMap((item, i) => (sameValue(item, run[i], shift) ? [] : [i]));
  if (unmatched.length === 0) return true;
  if (!isShifted(shift)) return false;
  const key = (item: unknown) => withoutDates(JSON.stringify(item));
  const free = new Map<string, number[]>();
  for (const i of unmatched) free.set(key(run[i]), [...(free.get(key(run[i])) ?? []), i]);
  return unmatched.every((i) => {
    const candidates = free.get(key(fixture[i])) ?? [];
    const match = candidates.findIndex((j) => sameValue(fixture[i], run[j], shift));
    if (match === -1) return false;
    candidates.splice(match, 1);
    return true;
  });
};

// ---------------------------------------------------------------------------
// Comparing a transcript with its fixture
// ---------------------------------------------------------------------------

const show = (value: unknown): string => {
  const text = value === undefined ? "(absent)" : JSON.stringify(value);
  return text.length > 300 ? `${text.slice(0, 300)}…` : text;
};

const differences = (expected: unknown, actual: unknown, at: string, out: string[], shift: Shift): void => {
  if (out.length >= 12) return;
  if (sameValue(expected, actual, shift)) return;
  const bothObjects =
    typeof expected === "object" && expected !== null && typeof actual === "object" && actual !== null &&
    Array.isArray(expected) === Array.isArray(actual);
  if (!bothObjects) {
    out.push(`    ${at || "(whole value)"}\n      fixture: ${show(expected)}\n      run:     ${show(actual)}`);
    return;
  }
  const keys = new Set([...Object.keys(expected as object), ...Object.keys(actual as object)]);
  for (const key of keys) {
    differences(
      (expected as Record<string, unknown>)[key],
      (actual as Record<string, unknown>)[key],
      Array.isArray(expected) ? `${at}[${key}]` : at ? `${at}.${key}` : key,
      out,
      shift,
    );
  }
};

/**
 * Pairs two sequences by their longest common subsequence, so a request one
 * side never made (a test that stopped early, or a request added since)
 * shows as missing instead of shifting every pairing after it.
 */
const align = (left: string[], right: string[]): { fixture?: number; run?: number }[] => {
  const lcs: number[][] = Array.from({ length: left.length + 1 }, () => new Array(right.length + 1).fill(0));
  for (let i = left.length - 1; i >= 0; i--) {
    for (let j = right.length - 1; j >= 0; j--) {
      lcs[i][j] = left[i] === right[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
    }
  }
  const steps: { fixture?: number; run?: number }[] = [];
  let [i, j] = [0, 0];
  while (i < left.length || j < right.length) {
    if (i < left.length && j < right.length && left[i] === right[j]) steps.push({ fixture: i++, run: j++ });
    else if (j < right.length && (i === left.length || lcs[i][j + 1] >= lcs[i + 1][j])) steps.push({ run: j++ });
    else steps.push({ fixture: i++ });
  }
  return steps;
};

const signature = (r: Exchange) => `${r.server} ${withoutDates(r.request)}`;
const compared = ({ request, status, headers, body }: Exchange) => ({ request, status, headers, body });
const comparedCall = ({ call, search, body }: UpstreamCall) => ({ call, search, body });

/** One step of a comparison: a pair, or a record only one side has, and whether a pair is the same answer. */
interface Step<T> {
  fixture?: T;
  run?: T;
  same: boolean;
  /** For a pair that differs, where. */
  out: string[];
  /** The run's position (or the fixture's, for a record only it has). */
  at: number;
}

const walk = (fixture: Transcript, run: Transcript) => {
  const dayOf = (r: Exchange | UpstreamCall, t: Transcript) => r.day ?? t.day;
  const requests: Step<Exchange>[] = align(fixture.requests.map(signature), run.requests.map(signature)).map((step) => {
    const [a, b] = [step.fixture === undefined ? undefined : fixture.requests[step.fixture], step.run === undefined ? undefined : run.requests[step.run]];
    const out: string[] = [];
    if (a && b) differences(compared(a), compared(b), "", out, shiftBetween(dayOf(a, fixture), dayOf(b, run)));
    return { fixture: a, run: b, same: Boolean(a && b) && out.length === 0, out, at: (step.run ?? step.fixture)! };
  });
  const upstream = new Map<string, Step<UpstreamCall>[]>();
  for (const key of [...new Set([...Object.keys(fixture.upstream), ...Object.keys(run.upstream)])].sort()) {
    const [a, b] = [fixture.upstream[key] ?? [], run.upstream[key] ?? []];
    const steps: Step<UpstreamCall>[] = [];
    for (let i = 0; i < Math.max(a.length, b.length); i++) {
      const out: string[] = [];
      if (a[i] && b[i]) differences(comparedCall(a[i]), comparedCall(b[i]), "", out, shiftBetween(dayOf(a[i], fixture), dayOf(b[i], run)));
      steps.push({ fixture: a[i], run: b[i], same: Boolean(a[i] && b[i]) && out.length === 0, out, at: i });
    }
    upstream.set(key, steps);
  }
  return { requests, upstream };
};

/** What differs between a test file's fixture and its transcript from this run. */
const compareFile = (name: string, fixture: Transcript, run: Transcript): string[] => {
  const problems: string[] = [];
  const { requests, upstream } = walk(fixture, run);
  const label = (r: Exchange) => (r.server === 0 ? r.request : `${r.request} (server ${r.server})`);
  for (const step of requests) {
    if (step.same) continue;
    if (!step.fixture) problems.push(`${name}: request ${step.at + 1} of this run, ${label(step.run!)}, is not in the fixture`);
    else if (!step.run) problems.push(`${name}: request ${step.at + 1} of the fixture, ${label(step.fixture)}, was not made by this run`);
    else problems.push(`${name}: request ${step.at + 1}, ${label(step.run)}\n${step.out.join("\n")}`);
  }
  for (const [key, steps] of upstream) {
    const [a, b] = [steps.filter((step) => step.fixture).length, steps.filter((step) => step.run).length];
    if (a !== b) problems.push(`${name}: ${key}: the fixture has ${a} calls, this run made ${b}`);
    for (const step of steps) {
      if (!step.same && step.fixture && step.run) problems.push(`${name}: ${key}: call ${step.at + 1}\n${step.out.join("\n")}`);
    }
  }
  return problems;
};

/**
 * `run` written over `fixture`: what this run answered the same way keeps the
 * fixture's bytes, recorded on the fixture's day, so a fixture written again
 * on another day changes only where an answer did. `undefined` when nothing
 * changed.
 */
const merge = (fixture: Transcript, run: Transcript): Transcript | undefined => {
  const { requests, upstream } = walk(fixture, run);
  const day = fixture.day ?? run.day;
  // A record taken from the run keeps the day it was recorded on.
  const dated = <T extends Exchange | UpstreamCall>(r: T): T => {
    const own = r.day ?? run.day;
    const { day: _, ...rest } = r;
    return own && (own.local !== day?.local || own.utc !== day?.utc) ? { ...rest, day: own } as T : rest as T;
  };
  let changed = false;
  const take = <T extends Exchange | UpstreamCall>(steps: Step<T>[]): T[] =>
    steps.flatMap((step) => {
      if (step.same) return [step.fixture!];
      changed = true;
      return step.run ? [dated(step.run)] : [];
    });
  const merged: Transcript = { requests: take(requests), upstream: {} };
  for (const [key, steps] of upstream) {
    const calls = take(steps);
    if (calls.length > 0) merged.upstream[key] = calls;
  }
  if (!changed) return undefined;
  return day && (merged.requests.length > 0 || Object.keys(merged.upstream).length > 0) ? { day, ...merged } : merged;
};

const sameAnswers = (fixture: Transcript, run: Transcript) => merge(fixture, run) === undefined;

// ---------------------------------------------------------------------------

/** The test files the last run left a transcript of, as `login.test.ts.json`. */
export const transcriptsOfRun = (): string[] => jsonFiles(TRANSCRIPT_DIR);

/** Fixtures whose test file is gone, in every zone. */
const orphans = (): string[] => {
  const tests = new Set(testFiles());
  return [DEFAULT_ZONE, ...fixtureZones()].flatMap((zone) =>
    jsonFiles(fixtureDir(zone))
      .filter((file) => !tests.has(file))
      .map((file) => path.join(fixtureDir(zone), file)),
  );
};

export const compareWithFixtures = (
  files: string[],
  { everyFile, zone }: { everyFile: boolean; zone: string },
): { compared: number; problems: string[] } => {
  const problems = orphans().map((file) => `${shown(file)} has no test file: remove it, or run with --update-fixtures`);
  // A full run checks every test file has a fixture, even one that started no server.
  const wanted = everyFile ? [...new Set([...testFiles(), ...files])].sort() : files;
  let compared = 0;
  for (const file of wanted) {
    const name = file.replace(/\.json$/, "");
    const [own, fallback] = [path.join(fixtureDir(zone), file), path.join(TRANSCRIPT_FIXTURE_DIR, file)];
    const fixturePath = fs.existsSync(own) ? own : fallback;
    if (!fs.existsSync(fixturePath)) {
      problems.push(`${name}: no fixture (${shown(fallback)}): write it with --update-fixtures`);
      continue;
    }
    if (!files.includes(file)) {
      problems.push(`${name}: left no transcript in this run`);
      continue;
    }
    compared++;
    const runPath = path.join(TRANSCRIPT_DIR, file);
    if (fs.readFileSync(fixturePath, "utf8") === fs.readFileSync(runPath, "utf8")) continue;
    problems.push(...compareFile(name, read(fixturePath), read(runPath)));
  }
  return { compared, problems };
};

/**
 * A zone's answers are told from UTC's by comparing them with the UTC fixture,
 * allowing for the days between the two recordings, counted in each one's own
 * zone. While the zone's date is not UTC's (in Los Angeles, from 4 or 5 pm
 * until midnight), that allowance includes the zone's own day of difference:
 * a date the zone names a day apart from UTC, such as the day of an instant
 * given at UTC midnight, passes for the UTC answer moved with the day. The
 * zone's fixture would then be removed, or not written, though its answers
 * differ. So a zone's fixtures are written only from records made while its
 * date was UTC's.
 */
const splitDay = (day: Day) => day.local !== day.utc;

const daysIn = (transcript: Transcript): Day[] =>
  [transcript.day, ...transcript.requests.map((r) => r.day), ...Object.values(transcript.upstream).flat().map((c) => c.day)].filter(
    (day): day is Day => day !== undefined,
  );

/** Why a zone's fixtures are not written while its date is not UTC's, on `day` (`is` now, or `was` then). */
export const zoneDayRefusal = (zone: string, day: Day, tense: "is" | "was") =>
  `the date ${tense} ${day.local} in ${zone} and ${day.utc} in UTC. While the two differ, a date ${zone} answers ` +
  `a day apart from UTC cannot be told from one that moved with the day. Run it again while they are the same.`;

/**
 * Writes the fixtures of `files` from this run's transcripts, for the zone it
 * ran in: in UTC the fixtures under `fixtures/transcripts/`, in another zone
 * its own fixture for each file whose answers there differ from the UTC one
 * (and none for the rest). With `everyFile`, a fixture whose test file is
 * gone is removed too. In another zone it writes nothing, and says why in
 * `refused`, when a record was made while that zone's date was not UTC's.
 */
export const updateFixtures = (
  files: string[],
  { everyFile, zone }: { everyFile: boolean; zone: string },
): { written: string[]; removed: string[]; notes: string[]; refused?: string } => {
  const written: string[] = [];
  const removed: string[] = [];
  const notes: string[] = [];
  const write = (file: string, transcript: Transcript) => {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, serialize(transcript));
    written.push(shown(file));
  };
  if (zone !== DEFAULT_ZONE) {
    const split = files.flatMap((file) => daysIn(read(path.join(TRANSCRIPT_DIR, file)))).find(splitDay);
    if (split) return { written, removed, notes, refused: `Not written: when this run recorded answers, ${zoneDayRefusal(zone, split, "was")}` };
  }
  const zoned = new Map(fixtureZones().map((z) => [z, new Set(jsonFiles(fixtureDir(z)))]));
  for (const file of files) {
    const run = read(path.join(TRANSCRIPT_DIR, file));
    const [utc, own] = [path.join(TRANSCRIPT_FIXTURE_DIR, file), path.join(fixtureDir(zone), file)];
    if (zone === DEFAULT_ZONE) {
      if (!fs.existsSync(utc)) {
        write(utc, run);
        continue;
      }
      const merged = merge(read(utc), run);
      if (!merged) continue;
      write(utc, merged);
      const others = [...zoned].filter(([, names]) => names.has(file)).map(([z]) => z);
      if (others.length > 0) notes.push(`${file} has its own fixture in ${others.join(", ")}: write it again there with --tz <zone> --update-fixtures`);
      continue;
    }
    if (!fs.existsSync(utc)) {
      notes.push(`${file}: no UTC fixture to compare this zone's answers with: write it first, without --tz`);
      continue;
    }
    if (sameAnswers(read(utc), run)) {
      if (fs.existsSync(own)) {
        fs.rmSync(own);
        removed.push(shown(own));
      }
      continue;
    }
    // Kept as close to the UTC fixture as the answers allow, so the two read side by side.
    const merged = merge(read(fs.existsSync(own) ? own : utc), run);
    if (merged) write(own, merged);
  }
  if (everyFile) {
    for (const file of orphans()) {
      fs.rmSync(file);
      removed.push(shown(file));
    }
  }
  return { written, removed, notes };
};

if (import.meta.main) {
  const filter = process.argv.slice(2);
  const files = transcriptsOfRun().filter((file) => filter.length === 0 || filter.some((f) => file.includes(f)));
  if (files.length === 0) {
    console.error(`No transcripts in ${shown(TRANSCRIPT_DIR)}: run the suite first.`);
    process.exit(2);
  }
  const { compared, problems } = compareWithFixtures(files, { everyFile: false, zone: process.env.TZ || DEFAULT_ZONE });
  if (problems.length > 0) {
    console.error(`The server answered differently from the fixtures in ${problems.length} place(s):\n`);
    for (const problem of problems) console.error(`  ${problem}\n`);
    process.exit(1);
  }
  console.log(`Transcripts match the fixtures across ${compared} test file(s).`);
}
