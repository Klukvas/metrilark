import { describe, expect, it, vi } from "vitest";

import { takeTokenFragment, tokenFailureText } from "@/lib/security/token-fragment";

const token = "A".repeat(43);

describe("mail-link fragment boundary", () => {
  it("extracts one token and clears the fragment before returning it", () => {
    const history = { state: { page: 1 }, replaceState: vi.fn() };
    expect(takeTokenFragment({ hash: `#t=${token}`, pathname: "/confirm-email", search: "?lang=ru" }, history)).toBe(token);
    expect(history.replaceState).toHaveBeenCalledWith({ page: 1 }, "", "/confirm-email?lang=ru");
  });
  it.each(["", "#t=", `#t=${token}&t=${token}`, "#t=not-a-token", `#t=${"A".repeat(44)}`, `#t=${"A".repeat(42)}%2B`])("clears and rejects an absent or malformed token: %s", (hash) => {
    const history = { state: null, replaceState: vi.fn() };
    expect(takeTokenFragment({ hash, pathname: "/recover", search: "" }, history)).toBeNull();
    expect(history.replaceState).toHaveBeenCalledWith(null, "", "/recover");
  });
  it("explains an ambiguous token result after 503", () => {
    expect(tokenFailureText("token_invalid", true)).toBe("Возможно, действие уже выполнено. Попробуйте войти или откройте ссылку из нового письма");
    expect(tokenFailureText("token_invalid", false)).toContain("Ссылка недействительна");
    expect(tokenFailureText("validation_failed", true)).toBeUndefined();
  });
});
