import path from "node:path";
import { fileURLToPath } from "node:url";
import tailwind from "@tailwindcss/vite";
import type { StorybookConfig } from "@storybook/react-vite";
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const config: StorybookConfig = {
  stories: ["../stories/**/*.stories.tsx"],
  framework: "@storybook/react-vite",
  async viteFinal(config) {
    const { mergeConfig } = await import("vite");
    return mergeConfig(config, { resolve: { alias: { "@fixtures": path.resolve(root, "../docs/contracts/fixtures"), "@": path.resolve(root, "src") } }, plugins: [tailwind()] });
  },
};
export default config;
