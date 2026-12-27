import Link from "next/link";
import type { RefObject } from "react";

import type { AuthTab } from "@/components/auth/auth-dialog";
import { publicPrimaryButtonClass, publicSecondaryButtonClass } from "@/components/controls";

const SECTIONS = [
  { title: "Отчёты", text: "Посетители и просмотры, источники и страницы за выбранный период." },
  { title: "Цели и воронки", text: "Какие действия совершают и на каком шаге уходят." },
  { title: "События приложений", text: "Из браузера и с вашего сервера по отдельному ключу." },
] as const;

interface StartPageProps {
  /** The dialog is open over the page: nothing behind it can be reached. */
  readonly isInert: boolean;
  readonly onOpen: (tab: AuthTab) => void;
  readonly signInLinkRef: RefObject<HTMLAnchorElement | null>;
}

export function StartPage({ isInert, onOpen, signInLinkRef }: StartPageProps) {
  // Real links, so opening in a new tab works; a plain click opens the dialog at once.
  const opensDialog = (tab: AuthTab) => ({
    prefetch: false, scroll: false,
    onNavigate: (event: { preventDefault: () => void }) => { event.preventDefault(); onOpen(tab); },
  });
  return <div inert={isInert}>
    <header className="border-b border-border pb-3 pl-[max(1rem,env(safe-area-inset-left))] pr-[max(1rem,env(safe-area-inset-right))] pt-[max(0.75rem,env(safe-area-inset-top))] sm:px-10 sm:py-3.5">
      <div className="flex items-center justify-between gap-4">
        <p className="text-lg font-bold">Metrilark</p>
        <nav aria-label="Доступ к аккаунту" className="flex gap-3">
          <Link href="/login" {...opensDialog("login")} ref={signInLinkRef} className={`${publicSecondaryButtonClass} min-h-11 px-5`}>Войти</Link>
          <Link href="/register" {...opensDialog("register")} className={`${publicPrimaryButtonClass} min-h-11 px-5 max-sm:hidden`}>Регистрация</Link>
        </nav>
      </div>
    </header>
    <main id="content" className="mx-auto max-w-[73rem] px-4 pb-[max(2.5rem,env(safe-area-inset-bottom))] pt-12 sm:px-8 sm:pt-28">
      <div className="mx-auto flex max-w-3xl flex-col sm:items-center sm:text-center">
        <h1 className="text-[2.0625rem] font-bold leading-[1.15] tracking-[-0.02em] sm:text-[3.25rem] sm:text-balance">Аналитика сайтов и событий внутри приложений</h1>
        <p className="mt-4 max-w-[38rem] text-base leading-[1.55] text-text-secondary sm:mt-6 sm:text-lg sm:leading-[1.6]">Проекты, отчёты, цели и воронки в одном кабинете. Браузерный счётчик не использует cookies.</p>
        <div className="mt-7 flex flex-col gap-3 sm:mt-9 sm:flex-row">
          <Link href="/register" {...opensDialog("register")} className={`${publicPrimaryButtonClass} min-h-12 px-6.5`}>Регистрация</Link>
          <Link href="/login" {...opensDialog("login")} className={`${publicSecondaryButtonClass} min-h-12 px-6.5`}>Войти</Link>
        </div>
      </div>
      <div className="mt-8 grid sm:mt-26.5 sm:grid-cols-3 sm:gap-12 sm:border-t sm:border-border sm:pt-9">
        {SECTIONS.map((section) => <section key={section.title} className="max-sm:border-t max-sm:border-border max-sm:py-4">
          <h2 className="text-lg font-bold">{section.title}</h2>
          <p className="mt-1 text-[0.9375rem] leading-[1.45] text-text-secondary sm:mt-2">{section.text}</p>
        </section>)}
      </div>
    </main>
  </div>;
}
