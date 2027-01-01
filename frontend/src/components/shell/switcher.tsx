"use client";

import { useEffect, useId, useRef, useState, type FocusEvent, type ReactNode } from "react";

/**
 * Disclosure with a list of links: the pattern for the organization and
 * project switchers. A `<select>` that navigates on change moves the user on
 * every arrow key (WCAG 3.2.2); here nothing happens until a link is
 * activated. Escape returns focus to the button; a click outside or Tab out
 * of the switcher closes the list. The current item's link carries
 * `aria-current` (set by the caller in `renderLink`).
 */

export interface SwitcherItem {
  readonly id: string;
  readonly label: string;
  readonly href: string;
}

interface SwitcherProps {
  readonly label: string;
  readonly currentLabel: string;
  readonly items: readonly SwitcherItem[];
  /** Renders the link; lets a caller use a full-page anchor or a client Link. */
  readonly renderLink: (item: SwitcherItem, close: () => void) => ReactNode;
  /** False in a one-row bar: the button's own sr-only prefix keeps the name «{label}: …». */
  readonly isLabelVisible?: boolean;
  /** Width of the switcher in its row; a full-width button capped at 18rem by default. */
  readonly widthClass?: string;
}

export function Switcher({ label, currentLabel, items, renderLink, isLabelVisible = true, widthClass = "max-w-72" }: SwitcherProps) {
  const listId = useId();
  const [isOpen, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!isOpen) {
      return;
    }
    const close = (returnFocus: boolean) => {
      setOpen(false);
      if (returnFocus) {
        buttonRef.current?.focus();
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        close(true);
      }
    };
    const onPointerDown = (event: PointerEvent) => {
      if (event.target instanceof Node && !rootRef.current?.contains(event.target)) {
        close(false);
      }
    };
    document.addEventListener("keydown", onKeyDown, true);
    document.addEventListener("pointerdown", onPointerDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
      document.removeEventListener("pointerdown", onPointerDown);
    };
  }, [isOpen]);

  const onBlur = (event: FocusEvent<HTMLDivElement>) => {
    if (!(event.relatedTarget instanceof Node && rootRef.current?.contains(event.relatedTarget))) {
      setOpen(false);
    }
  };

  return (
    <div ref={rootRef} onBlur={onBlur} className={`relative flex min-w-0 flex-col gap-1 ${isLabelVisible ? "" : widthClass}`}>
      {isLabelVisible ? <span className="text-xs text-text-secondary">{label}</span> : null}
      <button
        ref={buttonRef}
        type="button"
        aria-expanded={isOpen}
        aria-controls={listId}
        disabled={items.length === 0}
        onClick={() => setOpen((open) => !open)}
        className={`flex min-h-11 w-full ${isLabelVisible ? widthClass : ""} items-center justify-between gap-2 rounded-control border border-control-border bg-surface px-2 py-1.5 text-left text-sm`}
      >
        <span className="truncate">
          <span className="sr-only">{label}: </span>
          {currentLabel}
        </span>
        <span aria-hidden="true">▾</span>
      </button>
      <ul
        id={listId}
        hidden={!isOpen}
        className="absolute top-full z-30 mt-1 max-h-80 w-72 max-w-[calc(100vw-2rem)] overflow-y-auto rounded-control border border-control-border bg-surface p-1 shadow-md"
      >
        {items.map((item) => (
          <li key={item.id} className="rounded-control">
            {renderLink(item, () => setOpen(false))}
          </li>
        ))}
      </ul>
    </div>
  );
}

export const switcherLinkClass = (isCurrent: boolean): string =>
  `block break-words rounded-control px-2 py-2 text-sm ${
    isCurrent ? "border-l-[3px] border-selected-indicator bg-selected font-semibold text-on-selected" : "hover:bg-surface-raised"
  }`;
