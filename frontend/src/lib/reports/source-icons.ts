/**
 * Built-in icons for referrer sources (ADR-0010 п. 5): no external `img-src`
 * and no brand logos, only a generated monogram for each source name of
 * docs/contracts/referrer-sources.json. The list follows that table's version;
 * tests/unit/source-icons.test.ts fails when the two drift apart.
 */

export const REFERRER_SOURCES_VERSION = 1;

export const KNOWN_SOURCE_NAMES: readonly string[] = [
  "Google", "Gemini", "Gmail", "Bing", "Yandex", "DuckDuckGo", "Baidu", "Yahoo", "Ecosia", "Brave Search", "ChatGPT", "Perplexity", "Claude",
  "Facebook", "Instagram", "X", "LinkedIn", "Reddit", "YouTube", "TikTok", "Pinterest", "VK", "Telegram", "Hacker News", "GitHub",
];

// Literal class names so Tailwind emits them; the chart tokens hold 3:1 on
// every background in both themes (tests/unit/tokens.test.ts).
export const MONOGRAM_TONES = ["text-chart-1", "text-chart-2", "text-chart-3", "text-chart-4", "text-chart-5", "text-chart-6"] as const;

export type SourceIconModel =
  | { readonly kind: "monogram"; readonly letter: string; readonly tone: (typeof MONOGRAM_TONES)[number]; readonly label: string }
  | { readonly kind: "neutral"; readonly label: string };

const KNOWN_SOURCES: ReadonlySet<string> = new Set(KNOWN_SOURCE_NAMES);
export const DIRECT_SOURCE_LABEL = "Прямые заходы";
export const UNKNOWN_SOURCE_LABEL = "Источник без значка";

// A stable spread over the tones, so Google, Gemini, Gmail and GitHub do not
// share both letter and colour by construction of the list order.
function toneOf(name: string): (typeof MONOGRAM_TONES)[number] {
  const hash = [...name].reduce((sum, character) => (sum * 31 + (character.codePointAt(0) ?? 0)) % 1_000_003, 7);
  return MONOGRAM_TONES[hash % MONOGRAM_TONES.length] ?? MONOGRAM_TONES[0];
}

/** The icon for a `referrer_source` value: a monogram for a table source, the neutral icon for any other host and for `null` (direct). */
export function sourceIcon(source: string | null): SourceIconModel {
  if (source === null) return { kind: "neutral", label: DIRECT_SOURCE_LABEL };
  if (!KNOWN_SOURCES.has(source)) return { kind: "neutral", label: UNKNOWN_SOURCE_LABEL };
  return { kind: "monogram", letter: [...source][0]?.toUpperCase() ?? "", tone: toneOf(source), label: source };
}
