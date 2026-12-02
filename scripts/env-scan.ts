import { existsSync, readdirSync, readFileSync, statSync } from "fs";
import path from "path";
import ts from "typescript";

/**
 * Which environment variables the tree reads, for the `.env.example` check
 * (`src/server/env-example.test.ts`).
 *
 * The server is Rust (`src/server`), so most reads are `std::env::var`
 * calls; the TypeScript left (the client, the code it shares, the scripts and
 * the build config) is scanned too, so a read added there is not missed. Each
 * language has one extractor, and both work from the code's tokens or syntax
 * tree rather than its text, so a name in a comment, a log string or a test is
 * never mistaken for a read. An access the extractor cannot name — a computed
 * key, an alias, a reader of every variable — is reported as opaque rather
 * than dropped: a read the scan cannot see would make the check built on it
 * pass silently.
 */
export const REPO_ROOT = path.resolve(import.meta.dir, "..");

const TS_FILE = /\.(?:[mc]?[jt]sx?)$/;
const RUST_FILE = /\.rs$/;
const TS_TEST_FILE = /\.test\.[mc]?[jt]sx?$/;
// `target` is Cargo's build output; `tests` holds a crate's integration tests.
const SKIP_DIR = /^(?:node_modules|build|dist|coverage|target|tests|\.git)$/;

const sourceFiles = (dir: string): string[] =>
  readdirSync(dir).flatMap((entry) => {
    const full = path.join(dir, entry);
    if (statSync(full).isDirectory()) {
      return SKIP_DIR.test(entry) ? [] : sourceFiles(full);
    }
    if (TS_FILE.test(entry)) return TS_TEST_FILE.test(entry) ? [] : [full];
    return RUST_FILE.test(entry) ? [full] : [];
  });

const filesUnder = (roots: string[]): string[] =>
  roots.flatMap((root) => {
    const full = path.join(REPO_ROOT, root);
    if (!existsSync(full)) throw new Error(`scan root is missing: ${root}`);
    if (!statSync(full).isDirectory()) return [full];
    return sourceFiles(full);
  });

export interface Extraction {
  /** Variable names this file reads. */
  read: string[];
  /** Sites that reach the environment under a name the extractor cannot follow. */
  opaque: string[];
}

// ---------------------------------------------------------------------------
// TypeScript and JavaScript
// ---------------------------------------------------------------------------

const SCRIPT_KIND: Record<string, ts.ScriptKind> = {
  ".ts": ts.ScriptKind.TS,
  ".mts": ts.ScriptKind.TS,
  ".cts": ts.ScriptKind.TS,
  ".tsx": ts.ScriptKind.TSX,
  ".js": ts.ScriptKind.JS,
  ".mjs": ts.ScriptKind.JS,
  ".cjs": ts.ScriptKind.JS,
  ".jsx": ts.ScriptKind.JSX,
};

/**
 * `process.env` / `Bun.env`, in optional-chained form too.
 *
 * The client's `import.meta.env` is out of scope: Vite's own built-ins live
 * there alongside `VITE_*`, so it is a separate surface with a separate
 * contract, not an entry this template is expected to carry.
 */
const isEnvObject = (node: ts.Node): boolean =>
  ts.isPropertyAccessExpression(node) &&
  node.name.text === "env" &&
  ts.isIdentifier(node.expression) &&
  (node.expression.text === "process" || node.expression.text === "Bun");

/** `??=`, `||=`, `&&=` — an assignment whose whole point is to read first. */
const LOGICAL_ASSIGNMENT = new Set<ts.SyntaxKind>([
  ts.SyntaxKind.QuestionQuestionEqualsToken,
  ts.SyntaxKind.BarBarEqualsToken,
  ts.SyntaxKind.AmpersandAmpersandEqualsToken,
]);

/**
 * A variable the process assigns to itself is not a surface an operator
 * supplies. Logical assignment is the exception: `process.env.X ??= "default"`
 * exists to defer to whatever the operator supplied, so `X` stays a read.
 */
const isWriteTarget = (access: ts.Node): boolean => {
  const parent = access.parent;
  if (ts.isDeleteExpression(parent)) return true;
  if (ts.isPostfixUnaryExpression(parent)) return true;
  if (ts.isPrefixUnaryExpression(parent)) {
    return parent.operator === ts.SyntaxKind.PlusPlusToken || parent.operator === ts.SyntaxKind.MinusMinusToken;
  }
  if (ts.isBinaryExpression(parent) && parent.left === access) {
    const { kind } = parent.operatorToken;
    if (LOGICAL_ASSIGNMENT.has(kind)) return false;
    return kind >= ts.SyntaxKind.FirstAssignment && kind <= ts.SyntaxKind.LastAssignment;
  }
  return false;
};

const extractTypeScript = (file: string, label: string): Extraction => {
  const source = ts.createSourceFile(
    file,
    readFileSync(file, "utf8"),
    ts.ScriptTarget.Latest,
    true,
    SCRIPT_KIND[path.extname(file)] ?? ts.ScriptKind.TS,
  );
  const read: string[] = [];
  const opaque: string[] = [];
  const site = (node: ts.Node, reason: string) => {
    const { line } = source.getLineAndCharacterOfPosition(node.getStart(source));
    opaque.push(`${label}:${line + 1}: ${reason}`);
  };

  const visit = (node: ts.Node) => {
    if (isEnvObject(node)) {
      const parent = node.parent;
      if (ts.isPropertyAccessExpression(parent) && parent.expression === node) {
        if (!isWriteTarget(parent)) read.push(parent.name.text);
      } else if (ts.isElementAccessExpression(parent) && parent.expression === node) {
        const key = parent.argumentExpression;
        if (ts.isStringLiteralLike(key)) {
          if (!isWriteTarget(parent)) read.push(key.text);
        } else if (!isWriteTarget(parent)) {
          site(parent, "computed key");
        }
      } else if (ts.isVariableDeclaration(parent) && parent.initializer === node) {
        if (ts.isObjectBindingPattern(parent.name)) {
          for (const element of parent.name.elements) {
            const key = element.propertyName ?? element.name;
            if (element.dotDotDotToken) site(element, "rest binding");
            else if (ts.isIdentifier(key) || ts.isStringLiteralLike(key)) read.push(key.text);
            else site(element, "computed binding");
          }
        } else {
          site(parent, `bound to ${parent.name.getText(source)}`);
        }
      } else {
        site(node, `reached as ${ts.SyntaxKind[parent.kind]}`);
      }
    }
    ts.forEachChild(node, visit);
  };

  visit(source);
  return { read, opaque };
};

// ---------------------------------------------------------------------------
// Rust
// ---------------------------------------------------------------------------

interface Token {
  kind: "ident" | "string" | "punct" | "other";
  text: string;
  /** A string literal's contents, when it has no escapes. */
  value?: string;
  line: number;
}

const IDENT_START = /[A-Za-z_]/;
const IDENT_PART = /[A-Za-z0-9_]/;

/**
 * Rust source as tokens: identifiers, string literals, punctuation (`::`
 * as one), everything else as `other`. Comments are dropped, and string and
 * character literals are read whole, so nothing inside one is taken for code.
 */
const lexRust = (text: string): Token[] => {
  const tokens: Token[] = [];
  let line = 1;
  let i = 0;
  const push = (kind: Token["kind"], start: number, value?: string) => {
    const token: Token = { kind, text: text.slice(start, i), line };
    if (value !== undefined) token.value = value;
    tokens.push(token);
    line += (text.slice(start, i).match(/\n/g) ?? []).length;
  };
  // A "…" literal from the opening quote at `i`.
  const quoted = (start: number) => {
    let escaped = false;
    i++;
    while (i < text.length && text[i] !== '"') {
      if (text[i] === "\\") {
        escaped = true;
        i++;
      }
      i++;
    }
    i++;
    const body = text.slice(text.indexOf('"', start) + 1, i - 1);
    push("string", start, escaped ? undefined : body);
  };
  // An r"…" / r#"…"# literal from the `r` at `i`.
  const raw = (start: number) => {
    i++;
    let hashes = 0;
    while (text[i] === "#") {
      hashes++;
      i++;
    }
    const close = `"${"#".repeat(hashes)}`;
    const end = text.indexOf(close, i + 1);
    const bodyStart = i + 1;
    i = end === -1 ? text.length : end + close.length;
    push("string", start, text.slice(bodyStart, end === -1 ? text.length : end));
  };

  while (i < text.length) {
    const c = text[i];
    if (c === "\n") {
      line++;
      i++;
    } else if (/\s/.test(c)) {
      i++;
    } else if (c === "/" && text[i + 1] === "/") {
      while (i < text.length && text[i] !== "\n") i++;
    } else if (c === "/" && text[i + 1] === "*") {
      let depth = 0;
      do {
        if (text[i] === "/" && text[i + 1] === "*") {
          depth++;
          i += 2;
        } else if (text[i] === "*" && text[i + 1] === "/") {
          depth--;
          i += 2;
        } else {
          if (text[i] === "\n") line++;
          i++;
        }
      } while (depth > 0 && i < text.length);
    } else if (c === '"') {
      quoted(i);
    } else if ((c === "b" || c === "c") && text[i + 1] === '"') {
      const start = i++;
      quoted(start);
    } else if ((c === "b" || c === "c") && text[i + 1] === "r" && /["#]/.test(text[i + 2] ?? "")) {
      const start = i++;
      raw(start);
    } else if (c === "r" && (text[i + 1] === '"' || (text[i + 1] === "#" && /["#]/.test(text[i + 2] ?? "")))) {
      raw(i);
    } else if (c === "'" || (c === "b" && text[i + 1] === "'")) {
      // A character literal ('x', '\n', '\u{..}'), or a lifetime ('a, 'static).
      const start = i;
      if (c === "b") i++;
      if (text[i + 1] === "\\") {
        i += 2;
        while (i < text.length && text[i] !== "'") i++;
        i++;
        push("other", start);
      } else {
        const next = String.fromCodePoint(text.codePointAt(i + 1) ?? 0);
        if (text[i + 1 + next.length] === "'") {
          i += 2 + next.length;
          push("other", start);
        } else {
          i++;
          while (i < text.length && IDENT_PART.test(text[i])) i++;
          push("other", start);
        }
      }
    } else if (IDENT_START.test(c)) {
      const start = i;
      if (c === "r" && text[i + 1] === "#") i += 2;
      while (i < text.length && IDENT_PART.test(text[i])) i++;
      push("ident", start);
    } else if (/[0-9]/.test(c)) {
      const start = i;
      while (i < text.length && IDENT_PART.test(text[i])) i++;
      push("other", start);
    } else if (c === ":" && text[i + 1] === ":") {
      const start = i;
      i += 2;
      push("punct", start);
    } else if (c === "-" && text[i + 1] === ">") {
      const start = i;
      i += 2;
      push("punct", start);
    } else {
      const start = i++;
      push("punct", start);
    }
  }
  return tokens;
};

const OPEN: Record<string, string> = { "(": ")", "[": "]", "{": "}" };

/** The index of the bracket closing the one at `open`. */
const closing = (tokens: Token[], open: number): number => {
  let depth = 0;
  for (let i = open; i < tokens.length; i++) {
    const text = tokens[i].text;
    if (tokens[i].kind !== "punct") continue;
    if (text in OPEN) depth++;
    else if (text === ")" || text === "]" || text === "}") {
      depth--;
      if (depth === 0) return i;
    }
  }
  return tokens.length - 1;
};

/** The comma-separated parts of the group the bracket at `open` opens, as token ranges. */
const groupParts = (tokens: Token[], open: number): [number, number][] => {
  const close = closing(tokens, open);
  const parts: [number, number][] = [];
  let start = open + 1;
  for (let i = open + 1; i < close; i++) {
    if (tokens[i].kind === "punct" && tokens[i].text in OPEN) {
      i = closing(tokens, i);
    } else if (tokens[i].text === ",") {
      parts.push([start, i]);
      start = i + 1;
    }
  }
  if (start < close) parts.push([start, close]);
  return parts;
};

/**
 * Whether an attribute's tokens (between `[` and `]`) mark test-only code:
 * `cfg(test)`, `test`, or a runtime's test macro such as `tokio::test`.
 */
const isTestAttribute = (inner: Token[]): boolean => {
  const text = inner.map((token) => token.text).join("");
  return text === "cfg(test)" || /^(?:[a-z_]+::)?test(?:\(|$)/.test(text);
};

/**
 * Marks the tokens of test-only items: an item under a test attribute, up to
 * its closing brace or semicolon. Returns the names of `#[cfg(test)] mod x;`
 * modules, whose files are test code too.
 */
const markTestCode = (tokens: Token[]): { test: boolean[]; testModules: string[] } => {
  const test = new Array<boolean>(tokens.length).fill(false);
  const testModules: string[] = [];
  for (let i = 0; i < tokens.length; i++) {
    if (tokens[i].text !== "#" || test[i]) continue;
    const inner = tokens[i + 1]?.text === "!";
    const open = inner ? i + 2 : i + 1;
    if (tokens[open]?.text !== "[") continue;
    const close = closing(tokens, open);
    if (!isTestAttribute(tokens.slice(open + 1, close))) continue;
    // `#![cfg(test)]` makes the whole file test code.
    if (inner) return { test: test.fill(true), testModules };
    let end = close + 1;
    // Further attributes on the same item.
    while (tokens[end]?.text === "#" && tokens[end + 1]?.text === "[") end = closing(tokens, end + 1) + 1;
    const itemStart = end;
    for (; end < tokens.length; end++) {
      const text = tokens[end].text;
      if (text === ";") break;
      if (text === "{") {
        end = closing(tokens, end);
        break;
      }
      if (text === "(" || text === "[") end = closing(tokens, end);
    }
    const words = tokens.slice(itemStart, end + 1).map((token) => token.text);
    const mod = words.indexOf("mod");
    if (mod !== -1 && words[mod + 2] === ";") testModules.push(words[mod + 1]);
    for (let j = i; j <= end && j < tokens.length; j++) test[j] = true;
  }
  return { test, testModules };
};

interface Callable {
  /** The name it is called by; absent for a closure not bound by `let`. */
  name?: string;
  params: string[];
  /** Reached from other files: a `pub` function. */
  public: boolean;
  /** Token range of its body. */
  body: [number, number];
}

/** The name a parameter pattern binds: `name: &str`, `mut name`, `&name`. */
const paramName = (tokens: Token[], [start, end]: [number, number]): string => {
  const words = tokens.slice(start, end).filter((token) => token.text !== "mut" && token.text !== "&");
  return words[0]?.kind === "ident" ? words[0].text : "";
};

/** Functions and closures, with their parameters and the tokens of their bodies. */
const callables = (tokens: Token[]): Callable[] => {
  const found: Callable[] = [];
  for (let i = 0; i < tokens.length; i++) {
    if (tokens[i].text === "fn" && tokens[i + 1]?.kind === "ident") {
      let open = i + 2;
      if (tokens[open]?.text === "<") {
        for (let depth = 0; open < tokens.length; open++) {
          if (tokens[open].text === "<") depth++;
          else if (tokens[open].text === ">" && --depth === 0) break;
        }
        open++;
      }
      if (tokens[open]?.text !== "(") continue;
      let body = closing(tokens, open) + 1;
      while (body < tokens.length && tokens[body].text !== "{" && tokens[body].text !== ";") body++;
      if (tokens[body]?.text !== "{") continue;
      // Back over `async`, `const`, `unsafe`, `extern "C"` and `pub(crate)` to `pub`.
      let qualifier = i - 1;
      while (qualifier > 0 && (/^(?:async|const|unsafe|extern)$/.test(tokens[qualifier].text) || tokens[qualifier].kind === "string")) qualifier--;
      if (tokens[qualifier]?.text === ")") while (qualifier > 0 && tokens[qualifier].text !== "(") qualifier--;
      if (tokens[qualifier]?.text === "(") qualifier--;
      found.push({
        name: tokens[i + 1].text,
        params: groupParts(tokens, open).map((part) => paramName(tokens, part)),
        public: tokens[qualifier]?.text === "pub",
        body: [body, closing(tokens, body)],
      });
    } else if (tokens[i].text === "|" && /^(?:[(,={;]|move|return)$/.test(tokens[i - 1]?.text ?? "")) {
      let close = i + 1;
      while (close < tokens.length && tokens[close].text !== "|") close++;
      const params: string[] = [];
      let start = i + 1;
      for (let j = i + 1; j <= close; j++) {
        if (j === close || tokens[j].text === ",") {
          params.push(paramName(tokens, [start, j]));
          start = j + 1;
        } else if (tokens[j].text in OPEN) {
          j = closing(tokens, j);
        }
      }
      let bodyStart = close + 1;
      if (tokens[bodyStart]?.text === "->") while (bodyStart < tokens.length && tokens[bodyStart].text !== "{") bodyStart++;
      let bodyEnd = bodyStart;
      if (tokens[bodyStart]?.text === "{") bodyEnd = closing(tokens, bodyStart);
      else {
        for (; bodyEnd < tokens.length; bodyEnd++) {
          const text = tokens[bodyEnd].text;
          if (text in OPEN) bodyEnd = closing(tokens, bodyEnd);
          else if (text === ";" || text === "," || text === ")" || text === "}" || text === "]") break;
        }
      }
      // `let name = |…|` / `let name = move |…|`.
      const bindAt = tokens[i - 1]?.text === "move" ? i - 2 : i - 1;
      const bound = tokens[bindAt]?.text === "=" && tokens[bindAt - 2]?.text === "let" ? tokens[bindAt - 1].text : undefined;
      found.push({ name: bound, params, public: false, body: [bodyStart, bodyEnd] });
    }
  }
  return found;
};

/** `const NAME: &str = "VALUE";` and `static` alike: names to their string values. */
const stringConstants = (tokens: Token[]): Map<string, string> => {
  const constants = new Map<string, string>();
  for (let i = 0; i < tokens.length; i++) {
    if ((tokens[i].text !== "const" && tokens[i].text !== "static") || tokens[i + 1]?.kind !== "ident") continue;
    let j = i + 2;
    while (j < tokens.length && tokens[j].text !== "=" && tokens[j].text !== ";") j++;
    if (tokens[j]?.text === "=" && tokens[j + 1]?.kind === "string" && tokens[j + 2]?.text === ";" && tokens[j + 1].value !== undefined) {
      constants.set(tokens[i + 1].text, tokens[j + 1].value!);
    }
  }
  return constants;
};

interface RustFile {
  label: string;
  tokens: Token[];
  test: boolean[];
  callables: Callable[];
  constants: Map<string, string>;
}

const READERS = new Set(["var", "var_os"]);
const READ_ALL = new Set(["vars", "vars_os"]);

/**
 * Every read of the environment in a set of Rust files: `std::env::var("X")`
 * and `var_os`, with the name given as a literal, as a string constant, or as
 * the parameter of a helper (`fn env_or(name: &str, …)`, `let var = |name|
 * …`) whose callers each pass a literal or a constant. `#[cfg(test)]` and
 * `#[test]` items are left out, as are `#[cfg(test)] mod x;` files.
 *
 * Compile-time reads (`env!`, `option_env!`) are out of scope: they read the
 * build's environment, not the one the server runs with.
 */
const extractRust = (files: string[]): Map<string, Extraction> => {
  const parsed: RustFile[] = [];
  const testFiles = new Set<string>();
  for (const file of files) {
    const tokens = lexRust(readFileSync(file, "utf8"));
    const { test, testModules } = markTestCode(tokens);
    // `mod x;` in a/mod.rs, a/lib.rs or a/main.rs is a/x.rs; in a/y.rs it is a/y/x.rs.
    const base = path.basename(file, ".rs");
    const dir = ["mod", "lib", "main"].includes(base) ? path.dirname(file) : path.join(path.dirname(file), base);
    for (const name of testModules) {
      testFiles.add(path.join(dir, `${name}.rs`));
      testFiles.add(path.join(dir, name, "mod.rs"));
    }
    parsed.push({ label: path.relative(REPO_ROOT, file), tokens, test, callables: callables(tokens), constants: stringConstants(tokens) });
  }
  const live = parsed.filter((file) => !testFiles.has(path.join(REPO_ROOT, file.label)));

  const result = new Map<string, Extraction>();
  for (const file of live) result.set(file.label, { read: [], opaque: [] });
  const opaque = (file: RustFile, at: number, reason: string) => {
    result.get(file.label)!.opaque.push(`${file.label}:${file.tokens[at].line}: ${reason}`);
  };

  // The names an argument can stand for: a literal, or a constant of its file.
  const literal = (file: RustFile, [start, end]: [number, number]): string | undefined => {
    const words = file.tokens.slice(start, end).filter((token) => token.text !== "&");
    if (words.length !== 1) return undefined;
    if (words[0].kind === "string") return words[0].value;
    return words[0].kind === "ident" ? file.constants.get(words[0].text) : undefined;
  };

  // Every call of a helper, in the files that can reach it, by its parameter's position.
  const callsOf = (owner: RustFile, helper: Callable, index: number, read: (file: RustFile, name: string) => void) => {
    for (const file of helper.public ? live : [owner]) {
      const { tokens } = file;
      for (let i = 0; i < tokens.length; i++) {
        if (file.test[i] || tokens[i].text !== helper.name || tokens[i + 1]?.text !== "(") continue;
        // Its definition, and `std::env::var(` itself where the helper is called `var`.
        if (tokens[i - 1]?.text === "fn" || (tokens[i - 1]?.text === "::" && tokens[i - 2]?.text === "env")) continue;
        const method = tokens[i - 1]?.text === ".";
        const shift = method && helper.params[0] === "self" ? 1 : 0;
        const part = groupParts(tokens, i + 1)[index - shift];
        const name = part && literal(file, part);
        if (name === undefined) opaque(file, i, `${helper.name}() called with a variable name it cannot resolve`);
        else read(file, name);
      }
    }
  };

  for (const file of live) {
    const { tokens } = file;
    const reads = result.get(file.label)!.read;
    for (let i = 0; i < tokens.length; i++) {
      if (file.test[i]) continue;
      // `use std::env::var;` / `use std::env::{var, …}`: a reader called by a bare name.
      if (tokens[i].text === "use") {
        let end = i;
        while (end < tokens.length && tokens[end].text !== ";") end++;
        const words = tokens.slice(i, end).map((token) => token.text);
        const fromEnv = words.some((word, k) => word === "env" && words[k - 1] === "::" && words[k - 2] === "std");
        if (fromEnv && words.some((word) => READERS.has(word) || READ_ALL.has(word))) {
          opaque(file, i, "imports an environment reader by name; call it as std::env::var");
        }
        i = end;
        continue;
      }
      if (tokens[i].text !== "env" || tokens[i + 1]?.text !== "::") continue;
      // `std::env::…`, `::std::env::…`, or `env::…` after `use std::env`.
      if (tokens[i - 1]?.text === "::" && tokens[i - 2]?.text !== "std") continue;
      const reader = tokens[i + 2]?.text ?? "";
      if (READ_ALL.has(reader)) {
        opaque(file, i, `std::env::${reader}() reads every variable`);
        continue;
      }
      if (!READERS.has(reader)) continue;
      if (tokens[i + 3]?.text !== "(") {
        opaque(file, i, `std::env::${reader} passed as a value`);
        continue;
      }
      const parts = groupParts(tokens, i + 3);
      const name = parts.length === 1 ? literal(file, parts[0]) : undefined;
      if (name !== undefined) {
        reads.push(name);
        continue;
      }
      const words = parts.length === 1 ? tokens.slice(...parts[0]).filter((token) => token.text !== "&") : [];
      const param = words.length === 1 && words[0].kind === "ident" ? words[0].text : undefined;
      // The innermost function or closure around the read that takes the name as a parameter.
      const helper = param
        ? file.callables
            .filter((c) => c.body[0] <= i && i <= c.body[1] && c.params.includes(param))
            .sort((a, b) => a.body[1] - a.body[0] - (b.body[1] - b.body[0]))[0]
        : undefined;
      if (!helper?.name) {
        opaque(file, i, `std::env::${reader}() of a name it cannot resolve`);
        continue;
      }
      callsOf(file, helper, helper.params.indexOf(param!), (caller, read) => result.get(caller.label)!.read.push(read));
    }
  }
  return result;
};

// ---------------------------------------------------------------------------

/**
 * What each of `files` reads, by its path relative to the repository. Rust
 * files are read together: a helper's callers can be in another file.
 */
export const extract = (files: string[]): Map<string, Extraction> => {
  const result = extractRust(files.filter((file) => RUST_FILE.test(file)));
  for (const file of files.filter((file) => TS_FILE.test(file))) {
    const label = path.relative(REPO_ROOT, file);
    result.set(label, extractTypeScript(file, label));
  }
  return result;
};

/** The variables `roots` read, and the accesses whose name cannot be resolved. */
export const envReads = (roots: string[]): { read: Set<string>; opaque: string[] } => {
  const read = new Set<string>();
  const opaque: string[] = [];
  for (const extraction of extract(filesUnder(roots)).values()) {
    for (const name of extraction.read) {
      if (/^[A-Z_][A-Z0-9_]*$/.test(name)) read.add(name);
    }
    opaque.push(...extraction.opaque);
  }
  return { read, opaque: opaque.sort() };
};
