// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { AuthFeedback } from "@/components/auth/ui";

afterEach(() => { cleanup(); });

type Action = Parameters<typeof AuthFeedback>[0]["action"];
const waiting = (remaining: number): Action => ({ pending: false, error: null, remaining }) as unknown as Action;

describe("AuthFeedback cooldown", () => {
  it.each([[45, "45 с"], [90, "2 мин"], [3600, "1 ч 00 мин"]])("%i s → «Повторить можно через %s»", (remaining, text) => {
    render(<AuthFeedback action={waiting(remaining)} />);
    expect(screen.getByText(`Повторить можно через ${text}`)).toBeTruthy();
  });
});
