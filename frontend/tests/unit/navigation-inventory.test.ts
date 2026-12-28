import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";

import ts from "typescript";
import { describe, expect, it } from "vitest";

import { TOKEN_PAGE_PREFIXES } from "@/lib/security/routes";
import { auditHref, exportsHref, projectSettingsHref, propertyKeysHref, realtimeHref } from "@/lib/settings/settings-routes";

const sourceDir = path.resolve(import.meta.dirname, "../../src");
const appDir = path.join(sourceDir, "app");

function filesUnder(directory: string): string[] {
  return readdirSync(directory, { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile())
    .map((entry) => path.join(entry.parentPath, entry.name));
}

function routeOf(file: string): string {
  return `/${path.relative(appDir, path.dirname(file)).split(path.sep)
    .filter((segment) => segment !== "" && !/^\(.*\)$/.test(segment) && !segment.startsWith("@"))
    .join("/")}`;
}

const routes = filesUnder(appDir).filter((file) => path.basename(file) === "page.tsx").map(routeOf);

function resolves(target: string): boolean {
  const pathname = target.split(/[?#]/)[0]?.replace(/\/$/, "") || "/";
  return routes.some((route) => {
    const pattern = route.split("/").map((segment) => {
      if (/^\[\[\.\.\..+\]\]$/.test(segment)) return ".*";
      if (/^\[\.\.\..+\]$/.test(segment)) return ".+";
      return /^\[.+\]$/.test(segment) ? "[^/]+" : segment.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    }).join("/");
    return new RegExp(`^${pattern}$`).test(pathname);
  });
}

function descendants(node: ts.Node): ts.Node[] {
  return [node, ...node.getChildren().flatMap(descendants)];
}

type Target = { readonly target: string; readonly source: string };

/**
 * Inspect navigation construction sites, rather than maintaining a second link list.
 * Templates substitute one path segment for runtime IDs and enumerate conditional
 * branches. Local constants and function parameters (e.g. sidebar base paths) are
 * followed. Opaque forwarding props/current-path query updates are not evaluated;
 * their path constructors are checked at the originating href/redirect instead.
 * This is structural coverage, not execution of arbitrary runtime URL builders.
 */
function navigationTargets(text: string, filename: string): Target[] {
  const source = ts.createSourceFile(filename, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const nodes = descendants(source);
  const declarations = nodes.filter(ts.isVariableDeclaration);

  function values(node: ts.Node | undefined, seen: readonly ts.Node[] = []): string[] {
    if (node === undefined || seen.includes(node)) return [];
    const next = [...seen, node];
    if (ts.isStringLiteralLike(node)) return [node.text];
    if (ts.isJsxExpression(node)) return values(node.expression, next);
    if (ts.isParenthesizedExpression(node) || ts.isAsExpression(node)) return values(node.expression, next);
    if (ts.isConditionalExpression(node)) return [...values(node.whenTrue, next), ...values(node.whenFalse, next)];
    if (ts.isArrowFunction(node)) return values(node.body, next);
    if (ts.isIdentifier(node)) {
      const declaration = declarations.find((item) => ts.isIdentifier(item.name) && item.name.text === node.text);
      if (declaration) return values(declaration.initializer, next);
      const parameter = nodes.find((item): item is ts.ParameterDeclaration =>
        ts.isParameter(item) && ts.isIdentifier(item.name) && item.name.text === node.text);
      if (parameter && ts.isFunctionDeclaration(parameter.parent) && parameter.parent.name) {
        const fn = parameter.parent;
        const index = fn.parameters.indexOf(parameter);
        return nodes.filter(ts.isCallExpression)
          .filter((call) => ts.isIdentifier(call.expression) && call.expression.text === fn.name?.text)
          .flatMap((call) => values(call.arguments[index], next));
      }
    }
    if (ts.isTemplateExpression(node)) {
      return node.templateSpans.reduce((prefixes, span) => {
        const resolved = values(span.expression, next);
        // Unknown data IDs are a segment, never a wildcard that could hide /bogus.
        const substitutions = resolved.length > 0 ? resolved : ["sample-id"];
        return prefixes.flatMap((prefix) => substitutions.map((value) => `${prefix}${value}${span.literal.text}`));
      }, [node.head.text]);
    }
    if (ts.isPropertyAccessExpression(node) && node.name.text === "href" && ts.isNewExpression(node.expression)) {
      return values(node.expression.arguments?.[0], next);
    }
    if (ts.isElementAccessExpression(node) && ts.isIdentifier(node.expression)) {
      const name = node.expression.text;
      const initializer = declarations.find((item) => ts.isIdentifier(item.name) && item.name.text === name)?.initializer;
      if (initializer && ts.isObjectLiteralExpression(initializer)) {
        return initializer.properties.filter(ts.isPropertyAssignment).flatMap((property) => values(property.initializer, next));
      }
    }
    return [];
  }

  return nodes.flatMap((node): Target[] => {
    let expression: ts.Node | undefined;
    if (ts.isJsxAttribute(node) && /^href(?:For)?$/.test(node.name.getText(source))) expression = node.initializer;
    if (ts.isPropertyAssignment(node) && node.name.getText(source) === "href") expression = node.initializer;
    if (ts.isCallExpression(node) && /(?:^|\.)(?:push|replace|assign|redirect|navigate)$/.test(node.expression.getText(source))) {
      expression = node.arguments[0];
    }
    const line = source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1;
    return values(expression).filter((target) => target.startsWith("/") && !target.startsWith("//"))
      .map((target) => ({ target, source: `${filename}:${line}` }));
  });
}

describe("navigation inventory", () => {
  const files = filesUnder(sourceDir).filter((file) => /\.(ts|tsx)$/.test(file)
    && !file.endsWith("schema.gen.ts") && !file.includes(`${path.sep}mocks${path.sep}`));
  const targets = files.flatMap((file) => navigationTargets(readFileSync(file, "utf8"), file));

  it("resolves hrefs, local navigation constants and redirects to actual App Router pages", () => {
    expect(targets.length).toBeGreaterThan(30);
    expect(targets.filter(({ target }) => !resolves(target))).toEqual([]);
  });

  it("links the sidebar's events, goals and funnels to pages that exist", () => {
    const sidebar = targets.filter(({ source }) => source.includes(`shell${path.sep}sidebar-nav.tsx`)).map(({ target }) => target);
    for (const section of ["events", "goals", "funnels"]) {
      const target = `/o/sample-id/p/sample-id/${section}`;
      expect(sidebar.some((item) => item.endsWith(`/${section}`)), section).toBe(true);
      expect(resolves(target), section).toBe(true);
    }
  });

  it("points every 4-13 service route at a page that exists (built by functions the scan cannot follow)", () => {
    const organization = "org-example";
    const project = "project-example";
    const hrefs = [
      realtimeHref(organization, project), projectSettingsHref(organization, project), propertyKeysHref(organization, project),
      exportsHref(organization, project), auditHref(organization),
    ];
    expect(hrefs.filter((href) => !resolves(href))).toEqual([]);
    expect(new Set(hrefs).size).toBe(hrefs.length);
  });

  it("keeps the visible password recovery link pointed at the recovery request page", () => {
    const file = path.join(sourceDir, "components/auth/forms.tsx");
    const source = ts.createSourceFile(file, readFileSync(file, "utf8"), ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
    const link = descendants(source).find((node) => ts.isJsxElement(node)
      && node.children.some((child) => ts.isJsxText(child) && child.text.trim() === "Восстановить пароль"));
    expect(link).toBeDefined();
    const href = link && descendants(link).find((node) => ts.isJsxAttribute(node) && node.name.getText(source) === "href");
    expect(href && ts.isJsxAttribute(href) && href.initializer && ts.isStringLiteral(href.initializer) && href.initializer.text)
      .toBe("/recovery");
    expect(resolves("/recovery")).toBe(true);
  });

  it("serves all four token destinations emitted by the Rust mail templates", () => {
    const templates = readFileSync(path.resolve(sourceDir, "../../crates/storage/src/mail/templates.rs"), "utf8");
    const mailPaths = [...templates.matchAll(/const [A-Z_]+_PATH: &str = "(\/[^"#]*)";|Some\("(\/[^"#]*)"\)/g)]
      .map((match) => match[1] ?? match[2]);
    expect(mailPaths.every((target) => target !== undefined && resolves(target))).toBe(true);
    for (const target of TOKEN_PAGE_PREFIXES) {
      expect(mailPaths, target).toContain(target);
      expect(routes, target).toContain(target);
    }
    expect(TOKEN_PAGE_PREFIXES).toHaveLength(4);
    expect(routes).not.toContain("/verify");
    expect(routes).not.toContain("/email/confirm");
  });

  it("rejects newly added literal and dynamic 404s while ignoring backend API calls", () => {
    const targets = navigationTargets(`
      const org = "org-example";
      const nextHref = "/logni";
      const links = [{ href: \`/o/\${org}/bogus\` }];
      router.push(nextHref);
      api.GET("/v1/orgs/{org_id}/projects");
      const view = <Link href="/recovrey">Recover</Link>;
    `, "regression.tsx");
    expect(targets.map(({ target }) => target)).toEqual(["/o/org-example/bogus", "/logni", "/recovrey"]);
    expect(targets.every(({ target }) => !resolves(target))).toBe(true);
    expect(resolves("/o/org-example/p/project-example/settings?environment=staging#content")).toBe(true);
  });

  it("detects regressions injected into the current production link sources in memory", () => {
    for (const [filename, before, after] of [
      ["components/auth/forms.tsx", 'href="/recovery"', 'href="/recovrey"'],
      ["components/shell/org-switcher.tsx", "/projects`", "/bogus`"],
      ["components/shell/sidebar-nav.tsx", "${base}/overview", "${base}/bogus"],
      ["components/shell/sidebar-nav.tsx", "${base}/funnels`,", "${base}/funels`,"],
      ["components/shell/sidebar-nav.tsx", "${base}/goals`", "${base}/goal`"],
    ] as const) {
      const file = path.join(sourceDir, filename);
      const text = readFileSync(file, "utf8");
      expect(text, filename).toContain(before);
      const mutated = text.replace(before, after);
      const broken = navigationTargets(mutated, file).filter(({ target }) => !resolves(target));
      expect(broken.length, filename).toBeGreaterThan(0);
    }
  });
});
