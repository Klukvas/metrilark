"use client";

/** Route error boundary: no internals on screen, the digest identifies the log line. */
export default function RouteError({ error, reset }: { readonly error: Error & { digest?: string }; readonly reset: () => void }) {
  return (
    <main className="mx-auto flex max-w-md flex-col gap-3 p-6">
      <h1 className="text-2xl font-semibold">Что-то пошло не так</h1>
      <p className="text-sm text-text-secondary">
        Попробуйте ещё раз.{error.digest === undefined ? "" : ` Если ошибка повторится, сообщите код: ${error.digest}.`}
      </p>
      <button type="button" onClick={reset} className="min-h-11 self-start rounded-control border border-control-border bg-surface px-3">
        Повторить
      </button>
    </main>
  );
}
