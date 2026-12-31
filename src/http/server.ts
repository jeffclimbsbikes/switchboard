import { isIP } from "node:net";
import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";
import express from "express";
import type { JWTVerifyGetKey } from "jose";
import type { Config } from "../config.js";
import { type AccountsApi, AccountsService } from "../core/accounts.js";
import type { DashboardApi } from "../core/api.js";
import type { Db } from "../db.js";
import { requireBearer } from "./auth/bearer.js";
import { ClientResolver } from "./auth/clients.js";
import { createIdentify } from "./auth/identity.js";
import { canonicalResource, metadataRouter, oauthRouter } from "./auth/oauth.js";
import { migrate } from "./auth/store.js";
import { dashboardRouter } from "./dashboard/router.js";

export { listGrants, revokeAll } from "./auth/store.js";

export interface HttpAppOptions {
  config: Config;
  db: Db;
  createMcpServer: () => McpServer;
  /** Serves the read-only dashboard under /dashboard when given. */
  dashboard?: DashboardApi;
  /** Claude login accounts behind the dashboard card; defaults to one derived from the config. */
  accounts?: AccountsApi;
  now?: () => Date;
  accessKeys?: JWTVerifyGetKey;
  fetch?: typeof fetch;
}

export function listenHost(listen: string): string {
  const bracket = /^\[([^\]]+)\]/.exec(listen);
  if (bracket) return bracket[1] as string;
  const i = listen.lastIndexOf(":");
  return i === -1 ? listen : listen.slice(0, i);
}

export function isLoopbackHost(host: string): boolean {
  if (host === "localhost") return true;
  if (isIP(host) === 4) return host.startsWith("127.");
  return host === "::1";
}

export function createHttpApp(opts: HttpAppOptions): express.Express {
  const { config, db } = opts;
  const now = opts.now ?? (() => new Date());
  const auth = config.auth;
  const host = listenHost(config.listen);

  if (auth.login !== "cloudflare-access" && !isLoopbackHost(host)) {
    throw new Error(
      `auth.login = "${auth.login}" is only allowed when listening on loopback (listen = ${config.listen})`,
    );
  }
  if (auth.login !== "none" && !config.public_url) {
    throw new Error(`public_url is required when auth.login = "${auth.login}"`);
  }

  const app = express();
  app.disable("x-powered-by");

  const identify = createIdentify(auth, { accessKeys: opts.accessKeys, now });
  const mcpHandlers: express.RequestHandler[] = [];

  if (auth.login !== "none") {
    migrate(db);
    const issuer = (config.public_url as string).replace(/\/+$/, "");
    const resource = canonicalResource(`${issuer}/mcp`) as string;
    app.use(metadataRouter(issuer, resource));
    app.use(
      oauthRouter({
        db,
        now,
        issuer,
        resource,
        loginMode: auth.login,
        identify,
        clients: new ClientResolver(db, now, opts.fetch),
      }),
    );
    mcpHandlers.push(
      requireBearer({
        db,
        now,
        resource,
        resourceMetadataUrl: `${issuer}/.well-known/oauth-protected-resource/mcp`,
        machineClients: config.machine_clients,
      }),
    );
  }

  if (opts.dashboard) {
    app.use(
      dashboardRouter({
        config,
        db,
        dashboard: opts.dashboard,
        createMcpServer: opts.createMcpServer,
        identify,
        now,
        accounts: opts.accounts ?? new AccountsService({ config }),
      }),
    );
  }

  app.post("/mcp", ...mcpHandlers, express.json({ limit: "12mb" }), async (req, res) => {
    const server = opts.createMcpServer();
    const transport = new StreamableHTTPServerTransport({
      sessionIdGenerator: undefined,
      enableJsonResponse: true,
    });
    res.on("close", () => {
      void transport.close();
      void server.close();
    });
    try {
      await server.connect(transport);
      await transport.handleRequest(req, res, req.body);
    } catch {
      if (!res.headersSent) {
        res
          .status(500)
          .json({ jsonrpc: "2.0", error: { code: -32603, message: "Internal server error" }, id: null });
      }
    }
  });

  app.all("/mcp", (_req, res) => {
    res
      .status(405)
      .set("Allow", "POST")
      .json({
        jsonrpc: "2.0",
        error: { code: -32000, message: "Method not allowed" },
        id: null,
      });
  });

  app.use((err: unknown, req: express.Request, res: express.Response, next: express.NextFunction) => {
    if (res.headersSent) return next(err);
    const status = (err as { status?: unknown } | null)?.status;
    if (typeof status === "number" && status >= 400 && status < 500) {
      return void res
        .status(status)
        .json({ error: "invalid_request", error_description: "the request could not be read" });
    }
    console.error(`[switchboard] ${req.method} ${req.path} failed:`, err);
    res.status(500).json({ error: "server_error", error_description: "internal error" });
  });

  return app;
}
