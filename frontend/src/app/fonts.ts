import localFont from "next/font/local";

/**
 * Manrope from npm (`@fontsource-variable/manrope`): the files come through the
 * lockfile under the minimum release age, are served from our origin
 * (`font-src 'self'`), and `next/font` adds a size-adjusted fallback so
 * widths do not jump while the font loads (1-07 council, Q4).
 *
 * The package ships one file per script. `next/font/local` cannot give each
 * file its own `unicode-range`, so the scripts are two families in one stack:
 * Latin text uses the first, Cyrillic glyphs fall through to the second.
 * Only the last family gets the metric-adjusted fallback: a fallback on the
 * first one would catch Cyrillic glyphs before the Cyrillic file.
 */
export const manropeLatin = localFont({
  src: "../../node_modules/@fontsource-variable/manrope/files/manrope-latin-wght-normal.woff2",
  weight: "200 800",
  style: "normal",
  variable: "--font-manrope-latin",
  display: "swap",
  adjustFontFallback: false,
});

export const manropeCyrillic = localFont({
  src: "../../node_modules/@fontsource-variable/manrope/files/manrope-cyrillic-wght-normal.woff2",
  weight: "200 800",
  style: "normal",
  variable: "--font-manrope-cyrillic",
  display: "swap",
  adjustFontFallback: "Arial",
});
