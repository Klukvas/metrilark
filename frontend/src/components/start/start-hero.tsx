import type { AuthTab } from "@/components/auth/auth-dialog";
import { publicPrimaryButtonClass, publicSecondaryButtonClass } from "@/components/controls";
import { OverviewFigure } from "@/components/start/overview-figure";
import { AuthLink } from "@/components/start/start-links";

export function StartHero({ onOpen }: { readonly onOpen: (tab: AuthTab) => void }) {
  return <div className="mx-auto max-w-[73rem] px-4 pb-16 pt-12 sm:px-8 sm:pb-28 sm:pt-24">
    <div className="mx-auto flex max-w-3xl flex-col sm:items-center sm:text-center">
      <h1 className="text-[2.0625rem] font-bold leading-[1.15] tracking-[-0.02em] sm:text-[3.25rem] sm:text-balance">Аналитика сайтов и событий внутри приложений</h1>
      <p className="mt-4 max-w-[38rem] text-base leading-[1.55] text-text-secondary sm:mt-6 sm:text-lg sm:leading-[1.6]">Проекты, отчёты, цели и воронки в одном кабинете. Браузерный счётчик не использует cookies.</p>
      <div className="mt-7 flex flex-col gap-3 sm:mt-9 sm:flex-row">
        <AuthLink tab="register" onOpen={onOpen} className={`${publicPrimaryButtonClass} min-h-12 px-6.5`}>Регистрация</AuthLink>
        <AuthLink tab="login" onOpen={onOpen} className={`${publicSecondaryButtonClass} min-h-12 px-6.5`}>Войти</AuthLink>
      </div>
    </div>
    <OverviewFigure className="mt-12 sm:mt-20" />
  </div>;
}
