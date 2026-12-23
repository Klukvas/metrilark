import globals from "globals";
import tseslint from "typescript-eslint";

/**
 * The tracker runs on customers' pages: no console output outside debug mode,
 * no `any`, no floating promises (a lost rejection is a lost event). Type-aware
 * rules cover `src/` only, the code that ships; tests, the mock and scripts get
 * the syntax rules.
 */
export default tseslint.config(
  { ignores: ["dist/**", "node_modules/**", "playwright-report/**", "test-results/**"] },
  {
    files: ["src/**/*.ts"],
    extends: [tseslint.configs.recommendedTypeChecked],
    languageOptions: {
      globals: globals.browser,
      parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname },
    },
    rules: {
      "@typescript-eslint/no-floating-promises": "error",
      "@typescript-eslint/no-explicit-any": "error",
      "@typescript-eslint/no-non-null-assertion": "error",
      "@typescript-eslint/consistent-type-imports": "error",
      "no-console": "error",
      "no-restricted-globals": ["error", "localStorage", "sessionStorage", "indexedDB"],
      "no-restricted-properties": [
        "error",
        { object: "document", property: "cookie", message: "The tracker sets and reads no cookies (2-04)." },
        { object: "navigator", property: "storage", message: "The tracker keeps nothing on the device (2-04)." },
      ],
    },
  },
  {
    files: ["test/**/*.ts", "e2e/**/*.ts", "*.ts"],
    extends: [tseslint.configs.recommended],
    languageOptions: { globals: { ...globals.browser, ...globals.node } },
    rules: {
      "@typescript-eslint/no-explicit-any": "off",
      "@typescript-eslint/no-unused-vars": ["error", { argsIgnorePattern: "^_" }],
    },
  },
  {
    files: ["**/*.mjs"],
    languageOptions: { globals: globals.node },
  },
);
