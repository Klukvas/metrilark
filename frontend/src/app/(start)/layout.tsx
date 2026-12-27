import type { ReactNode } from "react";

import { StartScreen } from "@/components/start/start-screen";

/** `/`, `/login` and `/register` are one screen: the address only says whether the dialog is open, and on which tab. */
export default function StartLayout({ children }: { readonly children: ReactNode }) {
  return <><StartScreen />{children}</>;
}
