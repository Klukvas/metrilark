import { resolve4 } from "node:dns/promises";
import { isIP } from "node:net";
import { request as httpsRequest } from "node:https";
import { request as httpRequest, type ClientRequest, type IncomingMessage } from "node:http";
import { LIMITS, isRetryable } from "./limits.js";
import type { Resolver, Transport, WireRequest, WireResponse } from "./types.js";

/** No raw network error escapes this boundary: third-party error objects may contain headers. */
export class ConnectionError extends Error {
  constructor() {
    super("Connection failed");
    this.name = "ConnectionError";
  }
}
export class RequestError extends Error {
  constructor() {
    super("Request failed");
    this.name = "RequestError";
  }
}
const connectionCodes = new Set([
  "ECONNREFUSED",
  "ECONNRESET",
  "ETIMEDOUT",
  "EHOSTUNREACH",
  "ENETUNREACH",
  "EPIPE",
  "ENOTFOUND",
  "EAI_AGAIN",
]);
function connectionFailure(error: unknown): boolean {
  return (
    typeof error === "object" &&
    error !== null &&
    "code" in error &&
    typeof error.code === "string" &&
    connectionCodes.has(error.code)
  );
}
type Head = Omit<WireResponse, "body">;

function headOf(response: IncomingMessage): Head {
  const headers = Object.fromEntries(
    Object.entries(response.headers).flatMap(([key, value]) =>
      typeof value === "string" ? [[key, value]] : [],
    ),
  );
  return { status: response.statusCode ?? 0, headers };
}

/** Reads a body of at most LIMITS.responseBytes. */
function readBody(response: IncomingMessage, head: Head): Promise<WireResponse> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let length = 0;
    response.on("data", (chunk: Buffer) => {
      length += chunk.length;
      if (length > LIMITS.responseBytes) {
        response.destroy();
        reject(new RequestError());
      } else chunks.push(chunk);
    });
    response.on("end", () => {
      resolve({ ...head, body: Buffer.concat(chunks).toString("utf8") });
    });
    response.on("error", () => {
      reject(new ConnectionError());
    });
  });
}

/**
 * Bounds the TCP connect only, so a silent address quickly yields to the next
 * A record (ADR-0001 §11). TLS and the rest of the request are bounded by the
 * client's request timeout: a slow handshake is not a dead node.
 */
function boundTcpConnect(request: ClientRequest): void {
  request.on("socket", (socket) => {
    if (!socket.connecting) return;
    const timer = setTimeout(() => {
      request.destroy(Object.assign(new Error("Connection timeout"), { code: "ETIMEDOUT" }));
    }, LIMITS.connectionTimeoutMs);
    timer.unref();
    socket.once("connect", () => {
      clearTimeout(timer);
    });
    request.once("close", () => {
      clearTimeout(timer);
    });
  });
}

function requestAt(
  input: WireRequest,
  address: string,
  ca: string | Buffer | undefined,
): Promise<WireResponse> {
  return new Promise((resolve, reject) => {
    let terminal: WireResponse | undefined;
    const send = input.url.protocol === "https:" ? httpsRequest : httpRequest;
    const request = send(
      input.url,
      {
        method: "POST",
        headers: input.headers,
        signal: input.signal,
        ...(ca === undefined ? {} : { ca }),
        // Keep URL hostname for Host and certificate validation/SNI; replace only TCP lookup.
        lookup: (_hostname, options, callback) => {
          const family = isIP(address);
          if (options.all) callback(null, [{ address, family }]);
          else callback(null, address, family);
        },
        agent: false,
      },
      (response) => {
        const head = headOf(response);
        if (head.status !== 202 && !isRetryable(head.status)) terminal = { ...head, body: "" };
        input.onHeaders?.(head);
        // Project shutdown must not wait for optional error metadata.
        if (head.status === 410) {
          resolve({ ...head, body: "" });
          response.destroy();
          return;
        }
        readBody(response, head).then(resolve, (error: unknown) => {
          if (terminal) resolve(terminal);
          else reject(error instanceof Error ? error : new RequestError());
        });
      },
    );
    boundTcpConnect(request);
    request.on("error", (error: unknown) => {
      if (terminal) resolve(terminal);
      else reject(connectionFailure(error) ? new ConnectionError() : new RequestError());
    });
    request.end(input.body);
  });
}
export function createTransport(
  resolver: Resolver = resolve4,
  options: Readonly<{ ca?: string | Buffer }> = {},
): Transport {
  return async (input) => {
    let addresses: readonly string[];
    try {
      addresses = isIP(input.url.hostname.replace(/^\[|\]$/g, ""))
        ? [input.url.hostname.replace(/^\[|\]$/g, "")]
        : await resolver(input.url.hostname);
    } catch {
      throw new ConnectionError();
    }
    if (!addresses.length || addresses.some((address) => !isIP(address)))
      throw new ConnectionError();
    for (const address of addresses) {
      if (input.signal.aborted) throw new RequestError();
      try {
        return await requestAt(input, address, options.ca);
      } catch (error) {
        if (!(error instanceof ConnectionError)) throw new RequestError();
      }
    }
    throw new ConnectionError();
  };
}
