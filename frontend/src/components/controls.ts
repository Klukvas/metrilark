/** Shared hierarchy for auth and management forms, using the cabinet tokens. */
const buttonBase = "inline-flex min-h-11 items-center justify-center rounded-control text-sm font-semibold disabled:cursor-not-allowed disabled:opacity-60 aria-disabled:cursor-not-allowed aria-disabled:opacity-60";
const buttonBox = "border px-4 py-2";

export const primaryButtonClass = `${buttonBase} ${buttonBox} border-primary bg-primary text-on-primary hover:bg-primary/90 aria-disabled:hover:bg-primary`;
export const secondaryButtonClass = `${buttonBase} ${buttonBox} border-control-border bg-surface text-text-primary hover:bg-surface-raised aria-disabled:hover:bg-surface`;
export const destructiveButtonClass = `${buttonBase} ${buttonBox} border-danger bg-surface text-danger hover:bg-danger-subtle aria-disabled:hover:bg-surface disabled:border-control-border disabled:text-text-secondary disabled:hover:bg-surface aria-disabled:border-control-border aria-disabled:text-text-secondary`;
/** A compact secondary action in a row of a list (primary goal, rename): small type and padding, so the row's actions fit one line at 390. */
export const rowActionButtonClass = "inline-flex min-h-11 items-center whitespace-nowrap rounded-control border border-control-border bg-surface px-2 text-xs hover:bg-surface-raised disabled:cursor-not-allowed disabled:opacity-60";
/** A delete in a row of a list: quiet until it is chosen, a dialog asks for the rest. */
export const quietDestructiveButtonClass = "inline-flex min-h-11 items-center whitespace-nowrap rounded-control px-1.5 text-xs text-danger underline underline-offset-4 hover:bg-danger-subtle";
export const linkButtonClass = `${buttonBase} self-start py-2 text-text-secondary underline underline-offset-4 hover:text-text-primary aria-disabled:hover:text-text-secondary`;
/** The signed-out pages: height and side padding come from the place, colours from the public palette. */
const publicButtonBase = "inline-flex items-center justify-center rounded-control border py-2 text-[0.9375rem] font-semibold disabled:cursor-not-allowed disabled:opacity-60";
export const publicPrimaryButtonClass = `${publicButtonBase} border-transparent bg-primary text-on-primary not-disabled:hover:bg-primary/90`;
export const publicSecondaryButtonClass = `${publicButtonBase} border-control-border/45 bg-surface text-primary hover:bg-surface-raised`;
/**
 * The ring of an element that script focuses (after a failed check, a state
 * change, a step-up). `:focus-visible` does not match script focus after a
 * mouse click, so these targets show the ring on plain `:focus`.
 */
export const programmaticFocusRingClass = "focus:outline-2 focus:outline-focus";
/** The ring with the usual offset; a target that needs another offset takes the ring class and its own offset. */
export const programmaticFocusClass = `${programmaticFocusRingClass} focus:outline-offset-2`;
export const formLayoutClass = "flex flex-col gap-4";
/** A card of the signed-in account page. */
export const accountPanelClass = `${formLayoutClass} rounded-card border border-border bg-surface p-5`;
