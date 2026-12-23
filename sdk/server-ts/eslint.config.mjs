import js from "@eslint/js";
import tseslint from "typescript-eslint";

/**
 * Strict type-aware rules for a library that holds a backend key: no `any`,
 * no unhandled promises, no non-null assertions. Formatting belongs to
 * Prettier, so stylistic rules stay off.
 */
export default tseslint.config(
  { ignores: ["dist/", "node_modules/"] },
  js.configs.recommended,
  ...tseslint.configs.strictTypeChecked,
  {
    languageOptions: {
      parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname },
    },
    rules: {
      "@typescript-eslint/no-unused-vars": [
        "error",
        { varsIgnorePattern: "^_", argsIgnorePattern: "^_", ignoreRestSiblings: true },
      ],
      "@typescript-eslint/no-unnecessary-condition": [
        "error",
        { allowConstantLoopConditions: "only-allowed-literals" },
      ],
    },
  },
  {
    files: ["src/**/*.ts"],
    rules: {
      // Privacy rules strip control characters by design (privacy.md, stage 1).
      "no-control-regex": "off",
      // Strings are walked by code point on purpose: limits and cleaning count
      // Unicode scalar values, not grapheme clusters.
      "@typescript-eslint/no-misused-spread": "off",
    },
  },
  {
    // The public API is called from plain JavaScript too: these runtime
    // checks guard values the static types claim cannot occur.
    files: ["src/validation.ts"],
    rules: { "@typescript-eslint/no-unnecessary-condition": "off" },
  },
  {
    // Tests drive the SDK with fake async transports and inspect raw JSON.
    files: ["test/**/*.ts"],
    rules: {
      "no-control-regex": "off",
      "@typescript-eslint/no-misused-spread": "off",
      "@typescript-eslint/require-await": "off",
      "@typescript-eslint/no-unsafe-member-access": "off",
      "@typescript-eslint/no-unsafe-assignment": "off",
      "@typescript-eslint/no-unsafe-argument": "off",
      "@typescript-eslint/no-unsafe-call": "off",
      "@typescript-eslint/no-unsafe-return": "off",
      "@typescript-eslint/restrict-template-expressions": "off",
      "@typescript-eslint/no-confusing-void-expression": "off",
      "@typescript-eslint/restrict-plus-operands": "off",
      "@typescript-eslint/no-misused-promises": "off",
      "@typescript-eslint/no-unnecessary-type-parameters": "off",
    },
  },
  {
    files: ["eslint.config.mjs"],
    ...tseslint.configs.disableTypeChecked,
  },
);
