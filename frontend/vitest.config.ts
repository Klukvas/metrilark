import path from "node:path";
import { fileURLToPath } from "node:url";

import { defineConfig } from "vitest/config";

const root = path.dirname(fileURLToPath(import.meta.url));

export default defineConfig({
  resolve: {
    alias: {
      "@fixtures": path.resolve(root, "../docs/contracts/fixtures"),
      "@": path.resolve(root, "src"),
    },
  },
  test: {
    include: ["tests/unit/**/*.test.ts", "tests/unit/**/*.test.tsx", "tests/contract/**/*.test.ts", "tests/contract/**/*.test.tsx"],
    environment: "node",
    restoreMocks: true,
  },
});
