import { useEffect, type RefObject } from "react";

import type { AuthTab } from "@/components/auth/auth-dialog";
import { ClosingSection, StartFooter } from "@/components/start/closing-section";
import { ConnectSection } from "@/components/start/connect-section";
import { EventsSection } from "@/components/start/events-section";
import { FunnelsSection } from "@/components/start/funnels-section";
import { PrivacySection } from "@/components/start/privacy-section";
import { ReportsSection } from "@/components/start/reports-section";
import { StartHeader } from "@/components/start/start-header";
import { StartHero } from "@/components/start/start-hero";

interface StartPageProps {
  /** The dialog is open over the page: nothing behind it can be reached. */
  readonly isInert: boolean;
  readonly onOpen: (tab: AuthTab) => void;
  readonly signInLinkRef: RefObject<HTMLAnchorElement | null>;
}

/** `/#privacy` opened directly: the page appears after the session answer, too late for the browser's own jump. */
function useInitialSection() {
  useEffect(() => {
    if (window.location.hash !== "") document.getElementById(window.location.hash.slice(1))?.scrollIntoView();
  }, []);
}

export function StartPage({ isInert, onOpen, signInLinkRef }: StartPageProps) {
  useInitialSection();
  return <div inert={isInert}>
    <StartHeader onOpen={onOpen} signInLinkRef={signInLinkRef} />
    <main id="content">
      <StartHero onOpen={onOpen} />
      <ReportsSection />
      <FunnelsSection />
      <EventsSection />
      <ConnectSection />
      <PrivacySection />
      <ClosingSection onOpen={onOpen} />
    </main>
    <StartFooter />
  </div>;
}
