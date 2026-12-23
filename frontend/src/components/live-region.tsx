/**
 * One polite announcement for a screen reader. The region is always in the
 * DOM, so a text that appears in it later is read out; a region mounted
 * together with its text is often skipped. With `isVisible` the same text is
 * shown to everyone and the empty region takes no room.
 *
 * The hidden variant is absolutely positioned. Its parent must be positioned
 * (`relative`) and sit inside any scrolling or clipping container, or the
 * region is laid out where the parent's static position is — in a scrolled
 * table that is outside the clip and widens the page. Every use passes this
 * parent: the export status block, the key actions block, the step-up dialog.
 */
export function LiveRegion({ message, isVisible = false }: { readonly message: string; readonly isVisible?: boolean }) {
  return <p role="status" aria-live="polite" className={isVisible ? "text-sm empty:hidden" : "sr-only"}>{message}</p>;
}
