import { readFileSync } from "node:fs";
import { Agent, request } from "node:https";
import { AccountError, type AccountErrorCode } from "../core/accounts.js";
import { SwitchboardError } from "../core/api.js";
import { PEER_PREFIX } from "./protocol.js";

export type NetworkFailure = "refused" | "tls" | "timeout" | "other";

/** The peer could not be reached or would not talk to us: nothing came back from its API. */
export class PeerNetworkError extends Error {
  constructor(
    readonly kind: NetworkFailure,
    message: string,
  ) {
    super(message);
    this.name = "PeerNetworkError";
  }
}

export interface PeerEndpoint {
  id: string;
  url: string;
  ca: string;
  cert: string;
  key: string;
  timeout: number;
}

const ERROR_CODES = new Set([
  "not_found",
  "busy",
  "no_pending_request",
  "bad_answer",
  "bad_input",
  "capacity",
  "forbidden",
  "closed",
  "name_taken",
]);
const ACCOUNT_CODES = new Set(["not_found", "bad_input", "no_url", "expired"]);

/**
 * A peer that closes the connection right after the handshake, before any HTTP, is refusing our certificate:
 * with TLS 1.3 the client finishes its side of the handshake before the server checks the client certificate.
 */
export function classify(err: NodeJS.ErrnoException, afterHandshake = false): PeerNetworkError {
  const code = err.code ?? "";
  if (afterHandshake && (code === "ECONNRESET" || /hang up/.test(err.message))) {
    return new PeerNetworkError(
      "tls",
      `the peer closed the connection after the TLS handshake: ${err.message}`,
    );
  }
  const text = err.message;
  if (code === "ECONNREFUSED" || code === "EHOSTUNREACH" || code === "ENETUNREACH" || code === "ENOTFOUND") {
    return new PeerNetworkError("refused", text);
  }
  if (
    code.startsWith("ERR_SSL") ||
    code.startsWith("ERR_TLS") ||
    /CERT|SELF_SIGNED|UNABLE_TO_VERIFY|ISSUER/.test(code) ||
    /certificate|alert|handshake|ssl/i.test(text)
  ) {
    return new PeerNetworkError("tls", text);
  }
  if (code === "ETIMEDOUT") return new PeerNetworkError("timeout", text);
  return new PeerNetworkError("other", text);
}

export interface StreamHandlers {
  onOpen(): void;
  onEvent(event: { id?: string; type: string; data: string }): void;
  onClose(error?: PeerNetworkError): void;
}

const STREAM_IDLE_MS = 45_000;

/** Talks to one peer's `/peer/v1` API with this machine's client certificate, trusting only the peer's CA. */
export class PeerClient {
  private readonly agent: Agent;
  private readonly base: URL;

  constructor(readonly endpoint: PeerEndpoint) {
    this.base = new URL(endpoint.url);
    this.agent = new Agent({
      ca: readFileSync(endpoint.ca),
      cert: readFileSync(endpoint.cert),
      key: readFileSync(endpoint.key),
      minVersion: "TLSv1.3",
      keepAlive: false,
    });
  }

  get id(): string {
    return this.endpoint.id;
  }

  close(): void {
    this.agent.destroy();
  }

  private options(method: string, path: string, query?: Record<string, string | number | undefined>) {
    const url = new URL(`${PEER_PREFIX}/${path}`, this.base);
    for (const [k, v] of Object.entries(query ?? {})) if (v !== undefined) url.searchParams.set(k, String(v));
    return {
      method,
      agent: this.agent,
      hostname: url.hostname,
      port: url.port || 443,
      path: `${url.pathname}${url.search}`,
    };
  }

  /** JSON in, JSON out. Peer errors come back as `SwitchboardError` (or `AccountError`) with the peer's code. */
  call<T>(
    method: "GET" | "POST",
    path: string,
    opts: { body?: unknown; query?: Record<string, string | number | undefined>; timeoutMs?: number } = {},
  ): Promise<T> {
    const payload = opts.body === undefined ? undefined : Buffer.from(JSON.stringify(opts.body));
    return new Promise<T>((resolve, reject) => {
      let secured = false;
      const req = request(
        {
          ...this.options(method, path, opts.query),
          headers: {
            accept: "application/json",
            ...(payload && { "content-type": "application/json", "content-length": payload.length }),
          },
        },
        (res) => {
          const chunks: Buffer[] = [];
          res.on("data", (c: Buffer) => chunks.push(c));
          res.on("error", (err) => reject(classify(err)));
          res.on("end", () => {
            clearTimeout(timer);
            const text = Buffer.concat(chunks).toString("utf8");
            let parsed: unknown;
            try {
              parsed = text ? JSON.parse(text) : undefined;
            } catch {
              return reject(new PeerNetworkError("other", `${this.id} sent something that is not JSON`));
            }
            const status = res.statusCode ?? 0;
            if (status >= 200 && status < 300) return resolve(parsed as T);
            const body = (parsed ?? {}) as { error?: unknown; code?: unknown; account?: unknown };
            const message =
              typeof body.error === "string" ? body.error : `${this.id} answered HTTP ${status}`;
            const code = typeof body.code === "string" ? body.code : "";
            if (body.account === true) {
              return reject(
                new AccountError(ACCOUNT_CODES.has(code) ? (code as AccountErrorCode) : "bad_input", message),
              );
            }
            reject(
              new SwitchboardError(
                message,
                ERROR_CODES.has(code) ? (code as SwitchboardError["code"]) : "bad_input",
              ),
            );
          });
        },
      );
      const timer = setTimeout(
        () => req.destroy(new PeerNetworkError("timeout", `${this.id} did not answer in time`)),
        opts.timeoutMs ?? this.endpoint.timeout,
      );
      timer.unref();
      req.on("socket", (socket) => {
        socket.once("secureConnect", () => {
          secured = true;
        });
      });
      req.on("error", (err) => {
        clearTimeout(timer);
        reject(err instanceof PeerNetworkError ? err : classify(err, secured));
      });
      req.end(payload);
    });
  }

  /** The server-sent event stream. Dies quietly after a stretch with no data (the peer pings every 15 s). */
  stream(lastEventId: string | undefined, handlers: StreamHandlers): { close(): void } {
    let closed = false;
    let idle: NodeJS.Timeout | undefined;
    const finish = (error?: PeerNetworkError) => {
      if (closed) return;
      closed = true;
      clearTimeout(idle);
      handlers.onClose(error);
    };
    let secured = false;
    const req = request(
      {
        ...this.options("GET", "events"),
        headers: { accept: "text/event-stream", ...(lastEventId && { "last-event-id": lastEventId }) },
      },
      (res) => {
        if (res.statusCode !== 200) {
          res.resume();
          return finish(new PeerNetworkError("other", `${this.id} answered HTTP ${res.statusCode}`));
        }
        handlers.onOpen();
        const bump = () => {
          clearTimeout(idle);
          idle = setTimeout(
            () => req.destroy(new PeerNetworkError("timeout", "event stream went quiet")),
            STREAM_IDLE_MS,
          );
          idle.unref();
        };
        bump();
        let buffer = "";
        res.setEncoding("utf8");
        res.on("data", (chunk: string) => {
          bump();
          buffer += chunk;
          for (let end = buffer.indexOf("\n\n"); end !== -1; end = buffer.indexOf("\n\n")) {
            const block = buffer.slice(0, end);
            buffer = buffer.slice(end + 2);
            const event: { id?: string; type: string; data: string } = { type: "message", data: "" };
            for (const line of block.split("\n")) {
              if (line.startsWith(":")) continue;
              const colon = line.indexOf(":");
              const field = colon === -1 ? line : line.slice(0, colon);
              const value = colon === -1 ? "" : line.slice(colon + 1).replace(/^ /, "");
              if (field === "id") event.id = value;
              else if (field === "event") event.type = value;
              else if (field === "data") event.data += event.data ? `\n${value}` : value;
            }
            if (event.data || event.type !== "message") handlers.onEvent(event);
          }
        });
        res.on("end", () => finish());
        res.on("error", (err) => finish(classify(err)));
      },
    );
    req.on("socket", (socket) => {
      socket.once("secureConnect", () => {
        secured = true;
      });
    });
    req.on("error", (err) => finish(err instanceof PeerNetworkError ? err : classify(err, secured)));
    req.end();
    return {
      close: () => {
        closed = true;
        clearTimeout(idle);
        req.destroy();
      },
    };
  }
}
