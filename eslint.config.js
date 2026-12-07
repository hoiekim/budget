import js from "@eslint/js";
import tsParser from "@typescript-eslint/parser";
import tsPlugin from "@typescript-eslint/eslint-plugin";
import globals from "globals";

// The bun types declare Node's and Bun's globals for every file, so TypeScript
// accepts them in client code; this list is what refuses them.
const nonBrowserGlobals = [
  ...new Set([...Object.keys(globals.node), ...Object.keys(globals.bunBuiltin)]),
].filter((name) => !(name in globals.browser));

const tests = ["src/**/*.test.ts", "src/**/*.test.tsx"];

export default [
  {
    files: [
      "src/**/*.ts",
      "src/**/*.tsx",
      "scripts/**/*.ts",
      "scripts/**/*.tsx",
      "conformance/**/*.ts",
      "vite.config.ts",
    ],
    languageOptions: {
      parser: tsParser,
      parserOptions: {
        ecmaVersion: "latest",
        sourceType: "module",
      },
    },
    plugins: {
      "@typescript-eslint": tsPlugin,
    },
    rules: {
      // TypeScript-specific rules
      "@typescript-eslint/no-unused-vars": [
        "error",
        { argsIgnorePattern: "^_", varsIgnorePattern: "^_" },
      ],
      "@typescript-eslint/no-explicit-any": "error",

      // Disable base rules that conflict with TypeScript
      "no-unused-vars": "off",
      "no-undef": "off", // TypeScript handles this

      // From eslint:recommended but applicable
      "no-extra-boolean-cast": "error",
      "no-async-promise-executor": "error",
      "no-case-declarations": "error",
      "no-prototype-builtins": "error",

      // Helpful rules
      "no-console": "off", // Allow console
      "prefer-const": "error",
    },
  },
  {
    // The browser, and the tests and test helpers that run under happy-dom.
    files: ["src/client/**/*.ts", "src/client/**/*.tsx", "scripts/test-*.ts", "scripts/test-*.tsx"],
    ignores: ["src/client/sw.ts"],
    languageOptions: { globals: globals.browser },
  },
  {
    files: ["src/client/sw.ts"],
    languageOptions: { globals: globals.serviceworker },
  },
  {
    // Run by Bun or Node.
    files: [...tests, "scripts/**/*.ts", "scripts/**/*.tsx", "conformance/**/*.ts", "vite.config.ts"],
    languageOptions: { globals: globals.node },
  },
  {
    files: ["src/client/**/*.ts", "src/client/**/*.tsx"],
    ignores: tests,
    rules: {
      "no-restricted-globals": [
        "error",
        ...nonBrowserGlobals.map((name) => ({
          name,
          message: "The client runs in the browser, which has no such global.",
        })),
      ],
    },
  },
  {
    // Issue 847: the Plaid Node SDK must not reach the browser bundle. The client
    // takes its Plaid enums from src/client/common/lib/plaid-enums (and the
    // interfaces as types from there); only that module may import
    // "plaid", as a type-only re-export. A future value import fails lint
    // here instead of silently adding 400 kB to every page load.
    files: ["src/client/**/*.ts", "src/client/**/*.tsx"],
    rules: {
      "no-restricted-imports": [
        "error",
        {
          paths: [
            {
              name: "plaid",
              message:
                'Import Plaid enums from "client/common/lib/plaid-enums" instead — a value import of the SDK pulls plaid + axios into the browser bundle (issue 847).',
            },
          ],
        },
      ],
    },
  },
  {
    // The single sanctioned gateway: plaid-enums.ts re-exports the SDK's
    // interfaces as types. Must come after the ban above so it wins.
    files: ["src/client/common/lib/plaid-enums.ts"],
    rules: { "no-restricted-imports": "off" },
  },
  {
    ignores: ["build/**", "node_modules/**", "coverage/**", "target/**", "*.config.js"],
  },
];
