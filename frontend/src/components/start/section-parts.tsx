import type { ReactNode } from "react";

import type { StartSectionId } from "@/components/start/start-links";

/** A part of the page between two hairlines of the content's own width. */
export function PageSection({ id, className = "", children }: { readonly id: StartSectionId; readonly className?: string; readonly children: ReactNode }) {
  return <section aria-labelledby={id} className="mx-auto max-w-[73rem] px-4 sm:px-8">
    <div className={`border-t border-border py-16 sm:py-24 ${className}`}>{children}</div>
  </section>;
}

/** The heading of a part of the page: links lead to it and give it the focus. */
export function SectionHeading({ id, children }: { readonly id: StartSectionId; readonly children: ReactNode }) {
  return <h2 id={id} tabIndex={-1} className="scroll-mt-12 text-[1.75rem] font-bold leading-[1.2] tracking-[-0.015em] text-balance outline-hidden sm:text-[2.25rem]">{children}</h2>;
}

export function SectionText({ children }: { readonly children: ReactNode }) {
  return <p className="mt-4 max-w-[40rem] text-base leading-[1.6] text-text-secondary text-pretty sm:text-[1.0625rem]">{children}</p>;
}

interface ProductFigureProps {
  readonly title: string;
  /** The period or the project, on the right of the title. */
  readonly note?: string;
  readonly caption: string;
  readonly className?: string;
  readonly children: ReactNode;
}

/**
 * A panel of the cabinet with sample numbers. It is a picture: nothing in it
 * can be focused, and a screen reader hears the caption instead of the data.
 */
export function ProductFigure({ title, note, caption, className = "", children }: ProductFigureProps) {
  return <figure className={`min-w-0 ${className}`}>
    <div inert className="min-w-0 rounded-card border border-border bg-surface p-4 sm:p-6">
      <div className="mb-4 flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
        <p className="text-lg font-semibold">{title}</p>
        {note === undefined ? null : <p className="tabular text-sm text-text-secondary">{note}</p>}
      </div>
      {children}
    </div>
    <figcaption className="mt-3 text-sm text-text-secondary">{caption}</figcaption>
  </figure>;
}

export function CodeSample({ title, label, code }: { readonly title: string; readonly label: string; readonly code: string }) {
  return <div className="min-w-0">
    <h3 className="text-base font-bold">{title}</h3>
    <pre role="region" aria-label={label} tabIndex={0} className="mt-3 max-w-full overflow-x-auto rounded-control border border-border bg-surface-raised p-4 text-[0.8125rem] leading-relaxed"><code>{code}</code></pre>
  </div>;
}
