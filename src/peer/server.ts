import { readFileSync } from "node:fs";
import type { IncomingMessage, ServerResponse } from "node:http";
import { createServer, type Server } from "node:https";
import type { AddressInfo, Socket } from "node:net";
import type { Config } from "../config.js";
import { AccountError, type AccountsService } from "../core/accounts.js";
import { SwitchboardError } from "../core/api.js";
import type { SessionManager } from "../core/sessions.js";
import type { SessionBundle } from "../core/store.js";
import { VERSION } from "../mcp/server.js";
import { splitListen } from "../net.js";
import { formatEventId, PeerEvents } from "./events.js";
import { PEER_PREFIX, PEER_PROTOCOL } from "./protocol.js";

const BODY_LIMIT = 12 * 1024 * 1024;
const HEARTBEAT_MS = 15_000;

export interface PeerServerOptions {
  config: Config;
  manager: SessionManager;
  accounts: AccountsService;
  events?: PeerEvents;
}

class HttpError extends Error {
  constructor(
    readonly status: number,
    message: string,
    readonly code: string,
  ) {
    super(message);
  }
}

const STATUS: Record<string, number> = {
  not_found: 404,
  bad_input: 400,
  bad_answer: 400,
  forbidden: 403,
  busy: 409,
  no_pending_request: 409,
  capacity: 409,
  closed: 409,
  name_taken: 409,
  unreachable: 503,
  expired: 409,
  no_url: 502,
};

function send(res: ServerResponse, status: number, body: unknown): void {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    "content-type": "application/json",
    "content-length": Buffer.byteLength(text),
    "cache-control": "no-store",
  });
  res.end(text);
}

async function readJson(req: IncomingMessage): Promise<Record<string, unknown>> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of req) {
    size += (chunk as Buffer).length;
    if (size > BODY_LIMIT) throw new HttpError(413, "request body too large", "bad_input");
    chunks.push(chunk as Buffer);
  }
  if (size === 0) return {};
  try {
    const parsed: unknown = JSON.parse(Buffer.concat(chunks).toString("utf8"));
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed))
      return parsed as Record<string, unknown>;
  } catch {}
  throw new HttpError(400, "body must be a JSON object", "bad_input");
}

const str = (v: unknown): string | undefined => (typeof v === "string" && v ? v : undefined);
const int = (v: string | null): number | undefined => (v !== null && /^\d+$/.test(v) ? Number(v) : undefined);

function behalfOf(body: Record<string, unknown>): { email?: string } {
  const email = str(body.on_behalf_of)?.trim().toLowerCase();
  return email ? { email } : {};
}

export interface PeerServer {
  server: Server;
  events: PeerEvents;
  listen(): Promise<AddressInfo>;
  close(): Promise<void>;
}

/**
 * The peer API: a thin JSON adapter over this machine's own session manager, served over mutual TLS. It has
 * no route that runs a command, reads a file or takes a path; a caller can only pick a configured agent and
 * workspace. Per-user rules belong to the front door, which names the user it acts for in `on_behalf_of`.
 */
export function createPeerServer(options: PeerServerOptions): PeerServer {
  const { config, manager, accounts } = options;
  const settings = config.peer_server;
  if (!settings) throw new Error("no [peer_server] in the config");
  const events = options.events ?? new PeerEvents();
  manager.onChange((change) => events.push(change));

  const server = createServer(
    {
      key: readFileSync(settings.key),
      cert: readFileSync(settings.cert),
      ca: readFileSync(settings.client_ca),
      requestCert: true,
      rejectUnauthorized: true,
      minVersion: "TLSv1.3",
    },
    (req, res) => {
      handle(req, res).catch((err: unknown) => {
        if (res.headersSent) return void res.end();
        if (err instanceof HttpError) return send(res, err.status, { error: err.message, code: err.code });
        if (err instanceof SwitchboardError) {
          return send(res, STATUS[err.code] ?? 400, { error: err.message, code: err.code });
        }
        if (err instanceof AccountError) {
          return send(res, STATUS[err.code] ?? 400, { error: err.message, code: err.code, account: true });
        }
        console.error(`switchboard: peer request failed: ${err instanceof Error ? err.message : err}`);
        send(res, 500, { error: "internal error", code: "internal" });
      });
    },
  );
  server.on("tlsClientError", () => {});

  function stream(req: IncomingMessage, res: ServerResponse): void {
    res.writeHead(200, {
      "content-type": "text/event-stream",
      "cache-control": "no-store",
      connection: "keep-alive",
    });
    const write = (e: { n: number; change: unknown }) =>
      res.write(
        `id: ${formatEventId(events.boot, e.n)}\nevent: session\ndata: ${JSON.stringify(e.change)}\n\n`,
      );
    const lastId = req.headers["last-event-id"];
    if (typeof lastId === "string" && lastId) {
      const missed = events.replay(lastId);
      if (missed === "gap") res.write("event: resync\ndata: {}\n\n");
      else for (const e of missed) write(e);
    } else {
      res.write(": connected\n\n");
    }
    const unsubscribe = events.subscribe(write);
    const heartbeat = setInterval(() => res.write(": ping\n\n"), HEARTBEAT_MS);
    heartbeat.unref();
    const done = () => {
      clearInterval(heartbeat);
      unsubscribe();
    };
    req.on("close", done);
    res.on("close", done);
  }

  async function handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const url = new URL(req.url ?? "/", "https://peer.invalid");
    if (!url.pathname.startsWith(`${PEER_PREFIX}/`)) throw new HttpError(404, "not found", "not_found");
    const route = url.pathname
      .slice(PEER_PREFIX.length + 1)
      .split("/")
      .map(decodeURIComponent);
    const method = req.method ?? "GET";
    const q = url.searchParams;
    const [a, b, c] = route;

    if (method === "GET") {
      if (route.length === 1) {
        switch (a) {
          case "hello":
            return send(res, 200, {
              protocol: PEER_PROTOCOL,
              version: VERSION,
              boot: events.boot,
              ...(settings?.id && { id: settings.id }),
              capabilities: [...(settings?.allow_import ? ["import"] : [])],
            });
          case "agents":
            return send(res, 200, manager.agents({}));
          case "workspaces":
            return send(res, 200, manager.workspaces({}));
          case "sessions":
            return send(res, 200, manager.dashboardSessions());
          case "usage": {
            const hint = manager.usageHint({});
            return send(res, 200, { usage: manager.snapshot({}).usage, ...(hint && { hint }) });
          }
          case "accounts":
            return send(res, 200, accounts.accounts());
          case "events":
            return stream(req, res);
        }
      }
      if (a === "accounts" && b && route.length === 2) {
        const account = accounts.find(b);
        if (!account) throw new AccountError("not_found", "no such account");
        return send(res, 200, await accounts.status(account));
      }
      if (a === "sessions" && b && route.length === 3) {
        if (c === "wait") {
          const cursor = int(q.get("cursor"));
          const maxWaitMs = int(q.get("max_wait_ms"));
          return send(
            res,
            200,
            await manager.wait(b, {
              ...(cursor !== undefined && { cursor }),
              ...(maxWaitMs !== undefined && { maxWaitMs }),
            }),
          );
        }
        if (c === "detail") {
          const since = int(q.get("since"));
          const limit = int(q.get("limit"));
          return send(
            res,
            200,
            manager.detail(b, {
              ...(since !== undefined && { since }),
              ...(limit !== undefined && { limit }),
            }),
          );
        }
      }
    }

    if (method === "POST") {
      const body = await readJson(req);
      if (route.length === 1) {
        switch (a) {
          case "start": {
            const prompt = str(body.prompt);
            if (!prompt) throw new SwitchboardError("What should the agent do? The prompt is empty.");
            const name = str(body.name);
            return send(
              res,
              200,
              await manager.start(
                {
                  prompt,
                  ...(Array.isArray(body.attachments) && { attachments: body.attachments }),
                  ...(str(body.agent) && { agent: str(body.agent) as string }),
                  ...(str(body.workspace) && { workspace: str(body.workspace) as string }),
                  ...(str(body.model) && { model: str(body.model) as string }),
                  ...(str(body.title) && { title: str(body.title) as string }),
                  ...(name && { name }),
                },
                behalfOf(body),
              ),
            );
          }
          case "refresh-all":
            return send(res, 200, await manager.refreshAll({}));
          case "history": {
            const limit = typeof body.limit === "number" ? body.limit : undefined;
            return send(
              res,
              200,
              await manager.historyFor(
                {
                  ...(str(body.query) && { query: str(body.query) as string }),
                  ...(str(body.session) && { session: str(body.session) as string }),
                  ...(limit !== undefined && { limit }),
                },
                str(body.restrict_to)?.toLowerCase(),
              ),
            );
          }
          case "import": {
            if (!settings?.allow_import) {
              throw new HttpError(403, "importing sessions is not enabled on this machine", "forbidden");
            }
            return send(res, 200, manager.importSession(body as unknown as SessionBundle));
          }
        }
      }
      if (a === "sessions" && b && route.length === 3) {
        switch (c) {
          case "send": {
            const message = str(body.message);
            if (!message) throw new SwitchboardError("There is no message to send.");
            return send(
              res,
              200,
              await manager.send(
                b,
                message,
                {},
                {
                  ...(body.now === true && { now: true }),
                  ...(Array.isArray(body.attachments) && { attachments: body.attachments }),
                },
              ),
            );
          }
          case "respond": {
            const request = str(body.request);
            const answer = str(body.answer);
            if (!request || !answer) throw new SwitchboardError("request and answer must be strings");
            return send(res, 200, await manager.respond(b, request, answer, {}));
          }
          case "stop": {
            const mode = body.mode;
            if (mode !== "interrupt" && mode !== "close" && mode !== "clear_queue") {
              throw new SwitchboardError("mode must be interrupt, close or clear_queue");
            }
            return send(res, 200, await manager.stop(b, mode, {}));
          }
          case "refresh":
            return send(res, 200, await manager.refresh(b, {}));
        }
      }
      if (a === "accounts" && b && route.length === 3) {
        const account = accounts.find(b);
        if (!account) throw new AccountError("not_found", "no such account");
        if (c === "login") return send(res, 200, await accounts.startLogin(account));
        if (c === "code") {
          const loginId = str(body.login_id);
          const code = str(body.code);
          if (!loginId || !code) throw new AccountError("bad_input", "login_id and code must be strings");
          return send(res, 200, await accounts.submitCode(account, loginId, code));
        }
      }
    }
    throw new HttpError(404, "not found", "not_found");
  }

  // Not closeAllConnections(): it misses one still in its TLS handshake, which would then hold the server open.
  const sockets = new Set<Socket>();
  server.on("connection", (socket: Socket) => {
    sockets.add(socket);
    socket.once("close", () => sockets.delete(socket));
  });

  return {
    server,
    events,
    listen: () =>
      new Promise((resolve, reject) => {
        const { host, port } = splitListen(settings.listen);
        server.once("error", reject);
        server.listen(port, host, () => resolve(server.address() as AddressInfo));
      }),
    close: () =>
      new Promise((resolve) => {
        server.close(() => resolve());
        for (const socket of sockets) socket.destroy();
      }),
  };
}
