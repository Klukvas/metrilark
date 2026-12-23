import type { Metadata } from "next";

import { ConfirmEmailForm } from "@/components/auth/token-forms";
import { AuthFrame } from "@/components/auth/ui";

export const metadata: Metadata = { title: "Подтвердить новый email" };

export default function Page() {
  return <AuthFrame title="Подтвердить новый email"><ConfirmEmailForm /></AuthFrame>;
}
