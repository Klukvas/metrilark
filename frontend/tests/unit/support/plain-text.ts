/**
 * Testing Library collapses U+00A0 in the text it reads from the page, but not in a
 * matcher; run an expected string that came from a formatter through this first.
 */
export const plain = (text: string): string => text.replaceAll("\u00A0", " ");
