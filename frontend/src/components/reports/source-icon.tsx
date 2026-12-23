import { sourceIcon } from "@/lib/reports/source-icons";

const ICON_SIZE = 20;

/**
 * Inline SVG icon of a referrer source, drawn in theme tokens via
 * currentColor. `decorative` hides it from assistive technology when the
 * source name is already written next to it.
 */
export function SourceIcon({ source, decorative = false }: { readonly source: string | null; readonly decorative?: boolean }) {
  const icon = sourceIcon(source);
  const accessibility = decorative ? { "aria-hidden": true } : { role: "img", "aria-label": icon.label };
  const tone = icon.kind === "monogram" ? icon.tone : "text-text-secondary";
  return <svg viewBox={`0 0 ${ICON_SIZE} ${ICON_SIZE}`} width={ICON_SIZE} height={ICON_SIZE} focusable="false" className={`shrink-0 ${tone}`} {...accessibility}>
    {icon.kind === "monogram" ? <>
      <rect x="0.75" y="0.75" width="18.5" height="18.5" rx="5" fill="currentColor" fillOpacity="0.14" stroke="currentColor" strokeWidth="1.5" />
      <text x="10" y="14" textAnchor="middle" fill="currentColor" fontSize="11" fontWeight="700">{icon.letter}</text>
    </> : <g fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round">
      <circle cx="10" cy="10" r="8.25" />
      <path d="M1.75 10h16.5M10 1.75c2.2 2.3 3.3 5 3.3 8.25s-1.1 5.95-3.3 8.25M10 1.75C7.8 4.05 6.7 6.75 6.7 10s1.1 5.95 3.3 8.25" />
    </g>}
  </svg>;
}
