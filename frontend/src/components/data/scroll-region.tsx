"use client";

import { useLayoutEffect, useRef, useState, type ReactNode } from "react";

/**
 * A wide table inside a keyboard-focusable, horizontally scrolling region.
 * The edge shadows (`scroll-shadow` in globals.css) show on the side where
 * more columns wait; `hint` adds a line above the table, but only while the
 * table really is wider than its region, so a table that fits has no hint.
 */
export function ScrollRegion({ label, hint = false, children }: {
  readonly label: string; readonly hint?: boolean; readonly children: ReactNode;
}) {
  const regionRef = useRef<HTMLDivElement>(null);
  const [isOverflowing, setOverflowing] = useState(false);
  useLayoutEffect(() => {
    const region = regionRef.current;
    if (!hint || region === null) return;
    const measure = () => setOverflowing(region.scrollWidth > region.clientWidth + 1);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(region);
    if (region.firstElementChild !== null) observer.observe(region.firstElementChild);
    return () => observer.disconnect();
  }, [hint]);
  return <div className="flex min-w-0 flex-col gap-1">
    {hint && isOverflowing ? <p className="text-xs text-text-secondary">Таблица шире экрана: прокрутите её вбок.</p> : null}
    <div ref={regionRef} role="region" aria-label={`Таблица: ${label}`} tabIndex={0} className="scroll-shadow max-w-full overflow-x-auto">{children}</div>
  </div>;
}
