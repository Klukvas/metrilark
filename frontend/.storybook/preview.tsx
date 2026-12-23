import { useEffect, type ReactNode } from "react";
import "./preview.css";
import type { Preview } from "@storybook/react-vite";
import "@fontsource-variable/manrope";
import "../src/styles/globals.css";
function ThemeFrame({ theme, children }: { readonly theme: string; readonly children: ReactNode }) {
  useEffect(() => { document.documentElement.className = theme; }, [theme]);
  return <div className="min-h-screen bg-canvas p-4 text-text-primary">{children}</div>;
}
const preview: Preview = {
  globalTypes: { theme: { description: "Theme", toolbar: { icon: "paintbrush", items: ["light", "dark"], dynamicTitle: true } } },
  initialGlobals: { theme: "light" },
  decorators: [(Story, context) => <ThemeFrame theme={context.globals.theme === "dark" ? "dark" : "light"}><Story /></ThemeFrame>],
  parameters: { layout: "fullscreen" },
};
export default preview;
