import { cookies } from "next/headers";
import type { ReactNode } from "react";

import { AccountShell } from "@/components/account/account-shell";
import { parseTheme, THEME_COOKIE } from "@/lib/theme/theme";

export default async function AccountLayout({ children }: { readonly children: ReactNode }) {
  const theme = parseTheme((await cookies()).get(THEME_COOKIE)?.value);
  return <AccountShell theme={theme}>{children}</AccountShell>;
}
