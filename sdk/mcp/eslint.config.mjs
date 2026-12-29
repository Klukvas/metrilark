import js from "@eslint/js";
import tseslint from "typescript-eslint";

/**
 * Strict type-aware rules for a process that holds a read token: no `any`, no
 * unhandled promises, no non-null assertions. stdout is the MCP protocol, so
 * `console` is banned in the sources. Formatting belongs to Prettier.
 */
export default tseslint.config(
  { ignores: ["dist/", "node_modules/", "src/api/schema.gen.ts"] },
  js.configs.recommended,
  ...tseslint.configs.strictTypeChecked,
  {
    languageOptions: {
      parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname },
    },
  },
  {
    files: ["src/**/*.ts"],
    rules: { "no-console": "error" },
  },
  {
    files: ["**/*.mjs"],
    ...tseslint.configs.disableTypeChecked,
  },
);
