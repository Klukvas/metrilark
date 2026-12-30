import type { Metadata } from "next";

import { GoogleCallback } from "@/components/auth/google-callback";
import { AuthFrame } from "@/components/auth/ui";

export const metadata: Metadata = { title: "Вход через Google" };

export default function Page() {
  return <AuthFrame title="Вход через Google"><GoogleCallback /></AuthFrame>;
}
