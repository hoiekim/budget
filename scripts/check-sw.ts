#!/usr/bin/env bun
/**
 * Verifies the built service worker is a self-contained classic script so
 * `navigator.serviceWorker.register("/sw.js")` succeeds across browsers,
 * including Safari/iOS.
 */
const SW_PATH = "build/client/sw.js";

const code = await Bun.file(SW_PATH).text();
if (!code.trim()) {
  throw new Error(`${SW_PATH} is empty`);
}

const transpiler = new Bun.Transpiler({ loader: "js" });
const imports = transpiler.scanImports(code);
const { exports } = transpiler.scan(code);
if (imports.length > 0) {
  throw new Error(
    `${SW_PATH} contains module/runtime imports: ${imports.map((i) => `${i.kind}:${i.path}`).join(", ")}`
  );
}
if (exports.length > 0) {
  throw new Error(`${SW_PATH} contains module exports: ${exports.join(", ")}`);
}

// Parses as a classic script without executing it; catches `import.meta` and
// top-level `await`, which `scan()` accepts.
new Function(code);

export {};
