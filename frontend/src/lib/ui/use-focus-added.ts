import { useEffect, useRef, useState, type RefObject } from "react";

/**
 * Focus for an «Добавить …» button of a list (QA 4-02): once the new row is
 * on screen, its first field takes the focus, so a keyboard user types into
 * it at once instead of tabbing back through the list.
 */
export function useFocusAdded<T extends HTMLElement>(): { readonly listRef: RefObject<T | null>; readonly focusAdded: () => void } {
  const listRef = useRef<T>(null);
  const [requests, setRequests] = useState(0);
  useEffect(() => {
    if (requests === 0) return;
    listRef.current?.querySelector<HTMLElement>(":scope > li:last-child :is(input, select, textarea)")?.focus();
  }, [requests]);
  return { listRef, focusAdded: () => setRequests((count) => count + 1) };
}
