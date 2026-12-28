import { cookies } from "next/headers";
import type { ReactNode } from "react";

import { StartScreen } from "@/components/start/start-screen";
import { hasSessionCookie } from "@/lib/session/session-cookie";

/** `/`, `/login` and `/register` are one screen: the address only says whether the dialog is open, and on which tab. */
export default async function StartLayout({ children }: { readonly children: ReactNode }) {
  return <><StartScreen hasSessionCookie={hasSessionCookie(await cookies())} />{children}</>;
}
