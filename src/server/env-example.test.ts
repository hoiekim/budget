import { describe, it, expect, afterAll } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import path from "path";
import { REPO_ROOT, envReads, extract } from "../../scripts/env-scan";

/**
 * `.env.example` against the variables the code reads (`scripts/env-scan.ts`).
 *
 * The two directions ask different questions, so they scan different trees.
 *
 * "Is every read documented?" is about the knobs an operator supplies to the
 * running server, so it scans the server's crate, `src/server`, which holds
 * the healthcheck binary the runtime image runs as its HEALTHCHECK command
 * too. A one-off script's own env surface, and the host's build config, have
 * no business in a deployment's env file.
 *
 * "Is this entry dead?" is about whether anything at all reads the name, so it
 * spans every tree that ships or runs, root files included.
 *
 * Both name their root files rather than scanning the repo root. A directory
 * root's contents are not declared, so the missing-root throw in the scanner
 * cannot see them, and the verdict would then differ between this host and
 * the Docker builder, which copies only the root files the `Dockerfile` names.
 */
const SERVER_ROOTS = ["src/server"];
const ALL_ROOTS = ["src", "scripts", "vite.config.ts", "eslint.config.js"];

const documentedVariables = (): Set<string> =>
  new Set(
    [...readFileSync(path.join(REPO_ROOT, ".env.example"), "utf8").matchAll(/^#?\s*([A-Z_][A-Z0-9_]*)=/gm)].map(
      (match) => match[1],
    ),
  );

/**
 * Names that reach their reader by a route no static extraction can follow,
 * each with the reason. Declaring a name here is the only way it is exempted.
 */
const INDIRECTLY_READ: Record<string, string> = {};

describe(".env.example", () => {
  it("documents every variable the server reads", () => {
    const documented = documentedVariables();
    const undocumented = [...envReads(SERVER_ROOTS).read].filter((name) => !documented.has(name)).sort();
    expect(undocumented).toEqual([]);
  });

  it("documents no variable that is never read", () => {
    const { read } = envReads(ALL_ROOTS);
    const dead = [...documentedVariables()].filter((name) => !read.has(name) && !(name in INDIRECTLY_READ)).sort();
    expect(dead).toEqual([]);
  });

  /**
   * No exemption list, unlike the dead direction: an unfollowable env access is
   * a gap in what the other two assertions can see, so it is fixed at the call
   * site rather than declared. Tests may still copy the whole environment
   * (`{ ...process.env }`): test files and `#[cfg(test)]` code are not scanned.
   */
  it("has no env access whose variable name it cannot resolve", () => {
    expect(envReads(ALL_ROOTS).opaque).toEqual([]);
  });
});

/** The scanner on files written for the case: what each reads, and what it cannot follow. */
describe("the env scanner", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "env-scan-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));

  const scan = (files: Record<string, string>) => {
    for (const [name, text] of Object.entries(files)) writeFileSync(path.join(dir, name), text);
    const result = extract(Object.keys(files).map((name) => path.join(dir, name)));
    const read = [...result.values()].flatMap((e) => e.read).sort();
    const opaque = [...result.values()].flatMap((e) => e.opaque).map((site) => site.replace(/^.*?:\d+: /, "")).sort();
    return { read, opaque };
  };

  it("reads Rust literals, and nothing in strings, comments or test code", () => {
    const source = `
      use std::env;
      // std::env::var("IN_A_COMMENT")
      /* std::env::var("IN_A_BLOCK") /* nested */ std::env::var("STILL_IN_IT") */
      const QUOTE: char = '"';
      fn port<'a>(_: &'a str) -> String {
          let text = "std::env::var(\\"IN_A_STRING\\")";
          let raw = r#"std::env::var("IN_A_RAW_STRING")"#;
          std::env::var("PORT").unwrap_or(text.to_string() + raw)
      }
      fn flag() -> bool { env::var_os("FLAG").is_some() }
      #[cfg(test)]
      mod tests {
          fn t() { std::env::var("IN_TEST_MODULE").ok(); }
      }
      #[test]
      fn t() { std::env::var("IN_TEST_FN").ok(); }
      #[tokio::test(flavor = "multi_thread")]
      async fn u() { std::env::var("IN_ASYNC_TEST").ok(); }
      #[cfg(test)]
      mod helpers;
    `;
    // `mod helpers;` in a `mod.rs` is the `helpers.rs` beside it.
    expect(scan({ "mod.rs": source, "helpers.rs": 'fn x() { std::env::var("IN_TEST_FILE"); }' })).toEqual({ read: ["FLAG", "PORT"], opaque: [] });
  });

  it("follows a Rust name through a constant and through helpers to their callers", () => {
    const source = `
      const KEY: &str = "FROM_CONST";
      fn env_or(name: &str, default: &str) -> String {
          std::env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.to_string())
      }
      pub fn shared(name: &str) -> Option<String> { std::env::var(name).ok() }
      fn run() {
          let key = std::env::var(KEY);
          let host = env_or("FROM_FN", "localhost");
          let var = |name: &str| std::env::var(name).ok();
          let issuer = var("FROM_CLOSURE");
          let password_of = move |name: &str| std::env::var(name).unwrap_or_default();
          password_of("FROM_MOVE_CLOSURE");
      }
    `;
    expect(scan({ "b.rs": source, "c.rs": 'fn other() { crate::b::shared("FROM_OTHER_FILE"); }' })).toEqual({
      read: ["FROM_CLOSURE", "FROM_CONST", "FROM_FN", "FROM_MOVE_CLOSURE", "FROM_OTHER_FILE"],
      opaque: [],
    });
  });

  it("reports a Rust read whose name it cannot follow", () => {
    const source = `
      use std::env::var;
      fn helper(name: &str) -> Option<String> { std::env::var(name).ok() }
      fn run(key: String) {
          std::env::vars();
          std::env::var(format!("X_{}", key));
          ["A"].iter().map(|name| std::env::var(name));
          ["B"].iter().map(std::env::var);
          helper(&key);
      }
    `;
    expect(scan({ "d.rs": source }).opaque).toEqual([
      "helper() called with a variable name it cannot resolve",
      "imports an environment reader by name; call it as std::env::var",
      "std::env::var passed as a value",
      "std::env::var() of a name it cannot resolve",
      "std::env::var() of a name it cannot resolve",
      "std::env::vars() reads every variable",
    ]);
  });

  it("reads TypeScript accesses, and reports the ones it cannot name", () => {
    const source = `
      const a = process.env.DOT;
      const b = process.env["BRACKET"];
      const { DESTRUCTURED } = Bun.env;
      process.env.DEFAULTED ??= "1";
      process.env.WRITTEN = "1";
      const key = "X";
      const c = process.env[key];
      const all = process.env;
      export { a, b, c, all, DESTRUCTURED };
    `;
    expect(scan({ "e.ts": source })).toEqual({
      read: ["BRACKET", "DEFAULTED", "DESTRUCTURED", "DOT"],
      opaque: ["bound to all", "computed key"],
    });
  });
});
