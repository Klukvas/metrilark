/**
 * Shared hostile strings from ingestion (stage-4-screens.md, finding S-7) for
 * unit, mock and live E2E checks of 4-01, 4-02, 4-03, 4-13 and 4-10. `visible`
 * is what the screen must show literally: markup as text, and bidi or
 * zero-width characters as their visible mark. The expectations are written
 * out here, not derived from the component, so a broken renderer cannot
 * agree with itself.
 */

export type HostileString = {
  readonly name: string;
  readonly value: string;
  readonly visible: string;
};

// eslint-disable-next-line no-script-url -- hostile test data: every screen must show it as text and never link it
export const HOSTILE_SCRIPT_URL = "javascript:alert(1)";

export const HOSTILE_STRINGS: readonly HostileString[] = [
  { name: "img onerror", value: "<img src=x onerror=alert(1)>", visible: "<img src=x onerror=alert(1)>" },
  { name: "svg onload after a closed attribute", value: "\"><svg onload=alert(1)>", visible: "\"><svg onload=alert(1)>" },
  { name: "javascript URL", value: HOSTILE_SCRIPT_URL, visible: HOSTILE_SCRIPT_URL },
  { name: "right-to-left override", value: "invoice\u202Efdp.exe", visible: "invoice‹U+202E›fdp.exe" },
  { name: "zero-width space", value: "pay\u200Bpal", visible: "pay‹U+200B›pal" },
];

/** What a hostile string would create if rendered as HTML; nothing inside a data cell may match. */
export const HOSTILE_MARKUP_SELECTOR = "img, script, iframe, [onerror], [onload]";
