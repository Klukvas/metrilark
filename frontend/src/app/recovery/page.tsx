import type { Metadata } from "next";

import { EmailRequestForm } from "@/components/auth/forms";
import { AuthFrame } from "@/components/auth/ui";

export const metadata: Metadata = { title: "Восстановление доступа" };

export default function Page() {
  return <AuthFrame title="Восстановление доступа"><EmailRequestForm kind="recovery" /></AuthFrame>;
}
