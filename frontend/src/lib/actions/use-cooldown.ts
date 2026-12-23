"use client";

import { useEffect, useState } from "react";

export function useCooldown(until: number): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (until === 0) return;
    const timer = setInterval(() => { const time = Date.now(); setNow(time); if (time >= until) clearInterval(timer); }, 250);
    return () => clearInterval(timer);
  }, [until]);
  return Math.max(0, Math.ceil((until - now) / 1_000));
}
