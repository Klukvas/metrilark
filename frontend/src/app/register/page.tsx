import type { Metadata } from "next";

import { EmailRequestForm } from "@/components/auth/forms";
import { AuthFrame } from "@/components/auth/ui";

export const metadata: Metadata = { title: "Регистрация" };

export default function Page() {
  return <AuthFrame title="Регистрация"><EmailRequestForm kind="register" /></AuthFrame>;
}
