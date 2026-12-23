import type { Metadata } from "next";

import { LoginForm } from "@/components/auth/forms";
import { AuthFrame } from "@/components/auth/ui";

export const metadata: Metadata = { title: "Вход" };

export default function Page() {
  return <AuthFrame title="Вход"><LoginForm /></AuthFrame>;
}
