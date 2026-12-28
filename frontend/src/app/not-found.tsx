import { cookies } from "next/headers";
import Link from "next/link";

import { hasSessionCookie } from "@/lib/session/session-cookie";

export default async function NotFound() {
  const page = (
    <main className="mx-auto flex max-w-md flex-col gap-3 p-6">
      <h1 className="text-2xl font-semibold">Страница не найдена</h1>
      <p className="text-sm text-text-secondary">Проверьте адрес или вернитесь к списку проектов.</p>
      <Link href="/" className="underline">
        На главную
      </Link>
    </main>
  );
  // Without a session it is one of the public pages and takes their palette.
  return hasSessionCookie(await cookies()) ? page : <div className="public-surface min-h-dvh bg-canvas text-text-primary">{page}</div>;
}
