import Link from "next/link";

export default function NotFound() {
  return (
    <main className="mx-auto flex max-w-md flex-col gap-3 p-6">
      <h1 className="text-2xl font-semibold">Страница не найдена</h1>
      <p className="text-sm text-text-secondary">Проверьте адрес или вернитесь к списку проектов.</p>
      <Link href="/" className="underline">
        На главную
      </Link>
    </main>
  );
}
