import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import ts from "typescript";

/**
 * Runs a snippet of the connection instruction the way a customer would: the
 * TypeScript compiler checks it against the real API (`next/script` from this
 * package, `@metrilark/server` from the SDK sources in the repository), then
 * the code itself runs with the modules the test hands it.
 */

export const FRONTEND = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
export const REPOSITORY = path.resolve(FRONTEND, "..");

type PackageJson = Readonly<{ name: string; version: string; private?: boolean }>;

export function sdkPackage(sdk: "browser" | "server-ts"): PackageJson {
  return JSON.parse(readFileSync(path.join(REPOSITORY, "sdk", sdk, "package.json"), "utf8")) as PackageJson;
}

/** A server project: Node ESM, `@metrilark/server` resolved to the SDK sources. */
export const SERVER_PROJECT: Readonly<{ fileName: string; options: ts.CompilerOptions }> = {
  fileName: "snippet.mts",
  options: {
    target: ts.ScriptTarget.ES2022,
    module: ts.ModuleKind.NodeNext,
    moduleResolution: ts.ModuleResolutionKind.NodeNext,
    strict: true,
    noEmit: true,
    skipLibCheck: true,
    types: ["node"],
    typeRoots: [path.join(FRONTEND, "node_modules/@types")],
    paths: { "@metrilark/server": [path.join(REPOSITORY, "sdk/server-ts/src/index.ts")] },
  },
};

/** A Next.js project: `next/script` and React from this package's dependencies. */
export const NEXT_PROJECT: Readonly<{ fileName: string; options: ts.CompilerOptions }> = {
  fileName: "snippet.tsx",
  options: {
    target: ts.ScriptTarget.ES2022,
    lib: ["lib.dom.d.ts", "lib.es2022.d.ts"],
    module: ts.ModuleKind.ESNext,
    moduleResolution: ts.ModuleResolutionKind.Bundler,
    jsx: ts.JsxEmit.ReactJSX,
    strict: true,
    noEmit: true,
    skipLibCheck: true,
    types: [],
  },
};

/** Compiler errors of the snippet file alone; the SDK sources have their own CI. */
export function snippetTypeErrors(code: string, project: Readonly<{ fileName: string; options: ts.CompilerOptions }>): readonly string[] {
  const file = path.join(FRONTEND, project.fileName);
  const host = ts.createCompilerHost(project.options);
  const getSourceFile = host.getSourceFile.bind(host);
  const fileExists = host.fileExists.bind(host);
  const readFile = host.readFile.bind(host);
  const snippetHost: ts.CompilerHost = {
    ...host,
    getSourceFile: (name, version, ...rest) => (name === file ? ts.createSourceFile(name, code, version) : getSourceFile(name, version, ...rest)),
    fileExists: (name) => name === file || fileExists(name),
    readFile: (name) => (name === file ? code : readFile(name)),
  };
  const program = ts.createProgram([file], project.options, snippetHost);
  return ts
    .getPreEmitDiagnostics(program)
    .filter((diagnostic) => diagnostic.file === undefined || diagnostic.file.fileName === file)
    .map((diagnostic) => ts.flattenDiagnosticMessageText(diagnostic.messageText, "\n"));
}

type AsyncFunctionConstructor = new (...parameters: string[]) => (...values: unknown[]) => Promise<unknown>;
// eslint-disable-next-line @typescript-eslint/require-await -- only the constructor of an async function is needed.
const AsyncFunction = (async () => undefined).constructor as AsyncFunctionConstructor;

/**
 * Runs the snippet as a module whose imports are `modules`. Top-level await
 * is allowed, as in an ESM server file; `globals` shadow globals such as
 * `process`.
 */
export async function runSnippet(
  code: string,
  modules: Readonly<Record<string, unknown>>,
  globals: Readonly<Record<string, unknown>> = {},
): Promise<Readonly<Record<string, unknown>>> {
  const { outputText } = ts.transpileModule(code, {
    fileName: "snippet.tsx",
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true },
  });
  const moduleExports: Record<string, unknown> = {};
  const requireModule = (name: string): unknown => {
    if (!Object.hasOwn(modules, name)) throw new Error(`The snippet imports ${name}, which the test does not provide`);
    return modules[name];
  };
  const run = new AsyncFunction("require", "exports", ...Object.keys(globals), outputText);
  await run(requireModule, moduleExports, ...Object.values(globals));
  return moduleExports;
}
