import type { Metadata, Viewport } from "next";
import { cookies } from "next/headers";
import type { ReactNode } from "react";

import { manropeCyrillic, manropeLatin } from "@/app/fonts";
import { Providers } from "@/app/providers";
import { parseTheme, THEME_COOKIE, themeClass } from "@/lib/theme/theme";

import "@/styles/globals.css";

export const metadata: Metadata = {
  title: { default: "Metrilark", template: "%s — Metrilark" },
  // Private pages: never indexed, never followed.
  robots: { index: false, follow: false },
};

export const viewport: Viewport = {
  width: "device-width",
  initialScale: 1,
};

export default async function RootLayout({ children }: { readonly children: ReactNode }) {
  // Reading cookies keeps every page dynamic, as the private pages must be
  // (ADR-0009), and lets the server pick the theme class without a script.
  const cookieStore = await cookies();
  const theme = parseTheme(cookieStore.get(THEME_COOKIE)?.value);
  const classes = [manropeLatin.variable, manropeCyrillic.variable, themeClass(theme)].filter(Boolean).join(" ");

  return (
    <html lang="ru" className={classes}>
      <body className="min-h-dvh bg-canvas text-text-primary antialiased">
        <Providers>{children}</Providers>
      </body>
    </html>
  );
}
