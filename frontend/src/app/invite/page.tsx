import type { Metadata } from "next";

import { InvitationForm } from "@/components/auth/invitation-form";
import { AuthFrame } from "@/components/auth/ui";

export const metadata: Metadata = { title: "Приглашение в организацию" };

export default function Page() {
  return <AuthFrame title="Приглашение в организацию"><InvitationForm /></AuthFrame>;
}
