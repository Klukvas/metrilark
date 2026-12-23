import type { ReactNode } from "react";

/**
 * Strings that come from unauthenticated ingestion (paths, referrers,
 * sources, UTM, property values) and user-named goals and funnels
 * (stage-4-screens.md, finding S-7): rendered as text only, bidi controls and
 * zero-width characters shown as a visible mark, links only for http(s).
 */

// Bidi embeddings, overrides and isolates, the implicit marks, and the
// zero-width characters that hide inside an otherwise ordinary string.
const HIDDEN_CHARACTER_CLASS = String.raw`[\u061C\u200B-\u200F\u202A-\u202E\u2060\u2066-\u2069\uFEFF]`;
const HIDDEN_CHARACTERS = new RegExp(HIDDEN_CHARACTER_CLASS, "gu");
const HIDDEN_CHARACTER_SPLIT = new RegExp(`(${HIDDEN_CHARACTER_CLASS})`, "u");
const LINK_PROTOCOLS: ReadonlySet<string> = new Set(["http:", "https:"]);

const codePoint = (character: string): string => `U+${(character.codePointAt(0) ?? 0).toString(16).toUpperCase().padStart(4, "0")}`;
const hiddenMark = (character: string): string => `‹${codePoint(character)}›`;

/** The string with every hidden character replaced by its visible mark, e.g. `‹U+202E›`; for titles, labels and plain-text contexts. */
export function visibleDataString(value: string): string {
  return value.replace(HIDDEN_CHARACTERS, hiddenMark);
}

type DataTextPart = { readonly kind: "text"; readonly text: string } | { readonly kind: "hidden"; readonly codePoint: string };

/** Splits a data string into plain runs and hidden characters, in order. */
export function dataTextParts(value: string): readonly DataTextPart[] {
  return value.split(HIDDEN_CHARACTER_SPLIT).flatMap((piece, index): DataTextPart[] => {
    if (index % 2 === 1) return [{ kind: "hidden", codePoint: codePoint(piece) }];
    return piece === "" ? [] : [{ kind: "text", text: piece }];
  });
}

/** A data string as text, isolated by `<bdi>` so its direction cannot reorder the labels around it. */
export function DataText({ value, className }: { readonly value: string; readonly className?: string }) {
  return <bdi className={className}>{dataTextParts(value).map((part, index) => part.kind === "text"
    ? part.text
    : <span key={index} role="img" aria-label={`Скрытый символ ${part.codePoint}`} className="rounded-sm bg-surface-raised px-0.5 text-text-secondary">‹{part.codePoint}›</span>)}</bdi>;
}

/** The normalized absolute http(s) URL, or null for any other scheme, a relative reference or an unparsable string. */
export function safeLinkHref(value: string): string | null {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    // Not an absolute URL: the caller shows the value as text, which is the intended outcome.
    return null;
  }
  return LINK_PROTOCOLS.has(url.protocol) ? url.href : null;
}

/**
 * A link out of the dashboard for a URL from data; anything but http(s)
 * stays text. The label defaults to the original string, shown as data text.
 */
export function SafeLink({ href, children, className }: { readonly href: string; readonly children?: ReactNode; readonly className?: string }) {
  const label = children ?? <DataText value={href} />;
  const safeHref = safeLinkHref(href);
  if (safeHref === null) return <span className={className}>{label}</span>;
  return <a href={safeHref} target="_blank" rel="noopener noreferrer" className={className ?? "underline underline-offset-4"}>{label}</a>;
}
