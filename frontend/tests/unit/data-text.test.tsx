// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { DataText, SafeLink, dataTextParts, safeLinkHref, visibleDataString } from "@/components/data/data-text";
import { HOSTILE_MARKUP_SELECTOR, HOSTILE_SCRIPT_URL, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";

afterEach(cleanup);

const handlerAttributes = (root: Element): string[] =>
  [root, ...root.querySelectorAll("*")].flatMap((element) => element.getAttributeNames().filter((name) => name.startsWith("on")));

describe("DataText", () => {
  it.each(HOSTILE_STRINGS)("shows $name literally and creates no element or handler from it", ({ value, visible }) => {
    const { container } = render(<p>Источник: <DataText value={value} /></p>);
    const isolated = container.querySelector("bdi");
    expect(isolated?.textContent).toBe(visible);
    expect(container.querySelectorAll(HOSTILE_MARKUP_SELECTOR)).toHaveLength(0);
    expect(handlerAttributes(container)).toEqual([]);
    expect(container.textContent).toBe(`Источник: ${visible}`);
  });

  it("isolates the value in a bdi so it cannot reorder the label next to it", () => {
    const { container } = render(<p>Путь <DataText value={"\u05D0\u05D1 /path"} /> · 12</p>);
    expect(container.querySelector("p")?.childNodes[1]?.nodeName).toBe("BDI");
  });

  it("names each hidden character for assistive technology", () => {
    const { getByRole } = render(<DataText value={"a\u202Eb"} />);
    expect(getByRole("img", { name: "Скрытый символ U+202E" }).textContent).toBe("‹U+202E›");
  });

  it("leaves no bidi control or zero-width character in the rendered text", () => {
    const value = "\u202A\u202B\u202C\u202D\u202E\u2066\u2067\u2068\u2069\u200E\u200F\u061C\u200B\u200C\u200D\u2060\uFEFF";
    const { container } = render(<DataText value={`x${value}y`} />);
    expect(container.textContent).not.toMatch(/[\u061C\u200B-\u200F\u202A-\u202E\u2060\u2066-\u2069\uFEFF]/u);
    expect(container.querySelectorAll("[role=img]")).toHaveLength([...value].length);
  });
});

describe("visibleDataString", () => {
  it("replaces bidi and zero-width characters with a visible mark", () => {
    expect(visibleDataString("a\u202Eb\u200Bc\uFEFF")).toBe("a‹U+202E›b‹U+200B›c‹U+FEFF›");
    expect(visibleDataString("a\u061Cb\u2066c")).toBe("a‹U+061C›b‹U+2066›c");
  });

  it("keeps ordinary text, right-to-left letters and the string's own guillemets", () => {
    expect(visibleDataString("/blog/привет?x=‹y›")).toBe("/blog/привет?x=‹y›");
    expect(visibleDataString("\u05D0\u05D1")).toBe("\u05D0\u05D1");
  });

  it("splits consecutive hidden characters into one mark each", () => {
    expect(dataTextParts("\u202E\u202E")).toEqual([{ kind: "hidden", codePoint: "U+202E" }, { kind: "hidden", codePoint: "U+202E" }]);
    expect(dataTextParts("")).toEqual([]);
  });
});

describe("SafeLink", () => {
  it.each([
    [HOSTILE_SCRIPT_URL],
    [HOSTILE_SCRIPT_URL.toUpperCase()],
    ["java\tscript:alert(1)"],
    [` ${HOSTILE_SCRIPT_URL}`],
    ["data:text/html,<script>alert(1)</script>"],
    ["vbscript:msgbox(1)"],
    ["/relative/path"],
    ["//evil.example/path"],
    ["example.com"],
    ["mailto:user@example.com"],
    [""],
  ])("renders %j as text, not a link", (href) => {
    const { container } = render(<SafeLink href={href} />);
    expect(container.querySelector("a")).toBeNull();
    expect(container.querySelector("[href]")).toBeNull();
    expect(container.textContent).toBe(visibleDataString(href));
  });

  it.each([
    ["https://example.com/a?b=1", "https://example.com/a?b=1"],
    ["http://example.com", "http://example.com/"],
    ["HTTPS://Example.COM/x", "https://example.com/x"],
  ])("links %j with rel noopener noreferrer", (href, normalized) => {
    const { getByRole } = render(<SafeLink href={href} />);
    const link = getByRole("link");
    expect(link.getAttribute("href")).toBe(normalized);
    expect(link.getAttribute("rel")).toBe("noopener noreferrer");
    expect(link.getAttribute("target")).toBe("_blank");
    expect(link.textContent).toBe(href);
  });

  it("shows a hidden character in the label of a safe link as its mark", () => {
    const { getByRole } = render(<SafeLink href={"https://example.com/\u202Egnp.exe"} />);
    expect(getByRole("link").textContent).toBe("https://example.com/‹U+202E›gnp.exe");
  });

  it("keeps a given label and drops the link for an unsafe href", () => {
    const { container } = render(<SafeLink href={HOSTILE_SCRIPT_URL}>Открыть страницу</SafeLink>);
    expect(container.querySelector("a")).toBeNull();
    expect(container.textContent).toBe("Открыть страницу");
  });

  it("parses with URL, so only absolute http(s) survives", () => {
    expect(safeLinkHref("https://пример.рф/путь")).toBe("https://xn--e1afmkfd.xn--p1ai/%D0%BF%D1%83%D1%82%D1%8C");
    expect(safeLinkHref("ftp://example.com/file")).toBeNull();
    expect(safeLinkHref("http://")).toBeNull();
  });
});
