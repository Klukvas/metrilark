import Link from "next/link";

import type { AuthTab } from "@/components/auth/auth-dialog";
import { publicPrimaryButtonClass, publicSecondaryButtonClass } from "@/components/controls";
import { AuthLink, SectionLink, START_SECTIONS } from "@/components/start/start-links";

const footerLinkClass = "inline-flex min-h-11 items-center text-[0.9375rem] text-text-secondary hover:text-text-primary";

export function ClosingSection({ onOpen }: { readonly onOpen: (tab: AuthTab) => void }) {
  return <section aria-labelledby="start-now" className="mx-auto flex max-w-[73rem] flex-col gap-8 px-4 py-16 sm:px-8 sm:py-24 md:flex-row md:items-center md:justify-between">
    <div>
      <h2 id="start-now" className="text-[1.75rem] font-bold leading-[1.2] tracking-[-0.015em] sm:text-[2.25rem]">Подключите первый сайт</h2>
      <p className="mt-3 text-base leading-[1.6] text-text-secondary sm:text-[1.0625rem]">Для начала нужен только email. Пароль вы зададите по ссылке из письма.</p>
    </div>
    <div className="flex flex-col gap-3 sm:flex-row">
      <AuthLink tab="register" onOpen={onOpen} className={`${publicPrimaryButtonClass} min-h-12 px-6.5`}>Регистрация</AuthLink>
      <AuthLink tab="login" onOpen={onOpen} className={`${publicSecondaryButtonClass} min-h-12 px-6.5`}>Войти</AuthLink>
    </div>
  </section>;
}

export function StartFooter() {
  return <footer className="border-t border-border pb-[max(1.5rem,env(safe-area-inset-bottom))] pl-[max(1rem,env(safe-area-inset-left))] pr-[max(1rem,env(safe-area-inset-right))] pt-6 sm:px-10">
    <div className="flex flex-wrap items-center justify-between gap-x-10 gap-y-2">
      <p className="font-bold">Metrilark</p>
      <nav aria-label="Ссылки внизу страницы" className="flex flex-wrap gap-x-7">
        {START_SECTIONS.map(({ id, label }) => <SectionLink key={id} id={id} className={footerLinkClass}>{label}</SectionLink>)}
        <Link href="/recovery" prefetch={false} className={footerLinkClass}>Восстановить пароль</Link>
      </nav>
    </div>
  </footer>;
}
