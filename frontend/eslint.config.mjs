import nextVitals from "eslint-config-next/core-web-vitals";
import nextTypescript from "eslint-config-next/typescript";
import tseslint from "typescript-eslint";

/**
 * Lint rules that hold the security decisions of ADR-0003 п. 2, ADR-0009 and
 * ADR-0010 §5 in CI, not only in review. A deliberate exception needs an
 * inline disable with the reason next to it.
 */

const directive = (name) => `ExpressionStatement[directive='${name}']`;
const MUTATING_HANDLER = "/^(POST|PUT|PATCH|DELETE)$/";

const securityRestrictions = [
  {
    selector: directive("use server"),
    message: "Server Actions are forbidden: mutations go from the browser to /api through Caddy (ADR-0003 п. 2).",
  },
  {
    selector: directive("use cache"),
    message: "`use cache` is forbidden: private pages are dynamic and never cached (ADR-0009).",
  },
  ...[
    "MemberExpression[object.object.name='process'][object.property.name='env'][property.name=/^NEXT_PUBLIC_/]",
    "MemberExpression[object.object.name='process'][object.property.name='env'][computed=true][property.value=/^NEXT_PUBLIC_/]",
    "VariableDeclarator[init.object.name='process'][init.property.name='env'] > ObjectPattern > Property[key.name=/^NEXT_PUBLIC_/]",
    "Literal[value=/^NEXT_PUBLIC_/]",
  ].map((selector) => ({
    selector,
    message: "NEXT_PUBLIC_* is inlined into the browser bundle; the dashboard uses none (ADR-0009).",
  })),
];

const mutatingRouteHandlers = [
  {
    selector: `ExportNamedDeclaration > FunctionDeclaration[id.name=${MUTATING_HANDLER}]`,
    message: "Mutating Route Handlers are forbidden (ADR-0003 п. 2).",
  },
  {
    selector: `ExportNamedDeclaration > VariableDeclaration > VariableDeclarator[id.name=${MUTATING_HANDLER}]`,
    message: "Mutating Route Handlers are forbidden (ADR-0003 п. 2).",
  },
  {
    selector: `ExportNamedDeclaration > ExportSpecifier[exported.name=${MUTATING_HANDLER}]`,
    message: "Mutating Route Handlers are forbidden (ADR-0003 п. 2).",
  },
  {
    selector: `ExportNamedDeclaration > VariableDeclaration > VariableDeclarator > ObjectPattern > Property[value.name=${MUTATING_HANDLER}]`,
    message: "Mutating Route Handlers are forbidden (ADR-0003 п. 2).",
  },
];

export default tseslint.config(
  {
    ignores: [".next/**", "storybook-static/**", "node_modules/**", "playwright-report/**", "test-results/**", "next-env.d.ts", "src/lib/api/schema.gen.ts"],
  },
  ...nextVitals,
  ...nextTypescript,
  {
    files: ["**/*.ts", "**/*.tsx"],
    extends: [tseslint.configs.recommendedTypeChecked],
    languageOptions: {
      parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname },
    },
    rules: {
      "react/no-danger": "error",
      "no-script-url": "error",
      "no-restricted-syntax": ["error", ...securityRestrictions],
      "@typescript-eslint/no-floating-promises": "error",
      "@typescript-eslint/no-misused-promises": ["error", { checksVoidReturn: { attributes: false } }],
      "@typescript-eslint/no-explicit-any": "error",
      "@typescript-eslint/no-non-null-assertion": "error",
      "@typescript-eslint/consistent-type-imports": "error",
      "no-console": ["error", { allow: ["warn", "error"] }],
    },
  },
  {
    // Plain JavaScript in src is unusual here, but gets the same bans.
    files: ["src/**/*.{js,jsx,mjs}"],
    rules: { "no-restricted-syntax": ["error", ...securityRestrictions] },
  },
  {
    files: ["src/app/**/route.{ts,tsx,js,mjs,jsx}"],
    rules: {
      "no-restricted-syntax": ["error", ...securityRestrictions, ...mutatingRouteHandlers],
    },
  },
  {
    files: ["*.mjs", "scripts/**/*.mjs"],
    extends: [tseslint.configs.disableTypeChecked],
  },
);
