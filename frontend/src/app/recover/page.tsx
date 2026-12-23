import type { Metadata } from "next";

import { TokenPasswordForm } from "@/components/auth/token-forms";
import { AuthFrame } from "@/components/auth/ui";

export const metadata: Metadata = { title: "Новый пароль" };

export default function Page() {
  return <AuthFrame title="Новый пароль"><TokenPasswordForm kind="recover" /></AuthFrame>;
}
