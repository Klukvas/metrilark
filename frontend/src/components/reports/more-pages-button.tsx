import { secondaryButtonClass } from "@/components/management/ui";

/**
 * «Показать ещё» of a paged list. When the next page failed, the loaded
 * entries stay and the same button becomes «Повторить» under the reason, so
 * the keyboard user's place does not move.
 */

interface MorePagesButtonProps {
  readonly isFetching: boolean;
  readonly hasFailed: boolean;
  readonly onFetch: () => void;
}

export function MorePagesButton({ isFetching, hasFailed, onFetch }: MorePagesButtonProps) {
  const label = isFetching ? "Загружаем…" : hasFailed ? "Повторить" : "Показать ещё";
  return <div className="flex flex-col items-start gap-2">
    {hasFailed && !isFetching ? <p role="alert" className="text-sm">Не удалось загрузить следующие записи. Уже загруженные остались на месте.</p> : null}
    <button type="button" className={secondaryButtonClass} aria-disabled={isFetching || undefined} onClick={() => { if (!isFetching) onFetch(); }}>{label}</button>
  </div>;
}
