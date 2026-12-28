import type { RefObject } from "react";

import type { AuthTab } from "@/components/auth/auth-dialog";
import { publicPrimaryButtonClass, publicSecondaryButtonClass } from "@/components/controls";
import { AuthLink, SectionLink, START_SECTIONS } from "@/components/start/start-links";

interface StartHeaderProps {
  readonly onOpen: (tab: AuthTab) => void;
  readonly signInLinkRef: RefObject<HTMLAnchorElement | null>;
}

export function StartHeader({ onOpen, signInLinkRef }: StartHeaderProps) {
  return <header className="border-b border-border pb-3 pl-[max(1rem,env(safe-area-inset-left))] pr-[max(1rem,env(safe-area-inset-right))] pt-[max(0.75rem,env(safe-area-inset-top))] sm:px-10 sm:py-3.5">
    <div className="flex items-center justify-between gap-4">
      <p className="text-lg font-bold">Metrilark</p>
      {/* Narrower screens have the same links in the footer. */}
      <nav aria-label="Разделы страницы" className="flex gap-7 max-lg:hidden">
        {START_SECTIONS.map(({ id, label }) => <SectionLink key={id} id={id} className="inline-flex min-h-11 items-center text-[0.9375rem] font-medium text-text-secondary hover:text-text-primary">{label}</SectionLink>)}
      </nav>
      <nav aria-label="Доступ к аккаунту" className="flex gap-3">
        <AuthLink tab="login" onOpen={onOpen} ref={signInLinkRef} className={`${publicSecondaryButtonClass} min-h-11 px-5`}>Войти</AuthLink>
        <AuthLink tab="register" onOpen={onOpen} className={`${publicPrimaryButtonClass} min-h-11 px-5 max-sm:hidden`}>Регистрация</AuthLink>
      </nav>
    </div>
  </header>;
}
