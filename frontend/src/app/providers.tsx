"use client";

import { QueryClientProvider } from "@tanstack/react-query";
import { useState, type ReactNode } from "react";

import { createServices, ServicesContext } from "@/lib/services";
import { StepUpProvider } from "@/lib/actions/step-up";

export function Providers({ children }: { readonly children: ReactNode }) {
  const [services] = useState(createServices);

  return (
    <ServicesContext value={services}>
      <QueryClientProvider client={services.queryClient}>
        <StepUpProvider>{children}</StepUpProvider>
      </QueryClientProvider>
    </ServicesContext>
  );
}
