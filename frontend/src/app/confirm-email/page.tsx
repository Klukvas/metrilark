import type { Metadata } from "next";

import { TokenPasswordForm } from "@/components/auth/token-forms";
import { AuthFrame } from "@/components/auth/ui";

export const metadata: Metadata = { title: "Подтвердить email" };

export default function Page() {
  return <AuthFrame title="Подтвердить email"><TokenPasswordForm kind="verify" /></AuthFrame>;
}
