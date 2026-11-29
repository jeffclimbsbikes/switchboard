import { timingSafeEqual } from "node:crypto";
import { readFileSync } from "node:fs";
import type {} from "@modelcontextprotocol/sdk/server/auth/middleware/bearerAuth.js";
import type { NextFunction, Request, RequestHandler, Response } from "express";
import type { Db } from "../../db.js";
import { verifyAccess } from "./store.js";

export interface BearerOptions {
  db: Db;
  now: () => Date;
  resource: string;
  resourceMetadataUrl: string;
  machineClients?: Record<string, { token_file: string; user: string }>;
}

const LOOPBACK = new Set(["127.0.0.1", "::1", "::ffff:127.0.0.1"]);

/** The machine client whose token file holds `token`, for a direct loopback request; else undefined. */
export function machineClientFor(
  req: Request,
  token: string,
  clients: Record<string, { token_file: string; user: string }> = {},
): { name: string; user: string } | undefined {
  if (!LOOPBACK.has(req.socket.remoteAddress ?? "")) return undefined;
  if (req.header("cf-ray") || req.header("cf-connecting-ip")) return undefined;
  const got = Buffer.from(token);
  for (const [name, c] of Object.entries(clients)) {
    let want: Buffer;
    try {
      want = Buffer.from(readFileSync(c.token_file, "utf8").trim());
    } catch {
      continue;
    }
    if (want.length >= 32 && want.length === got.length && timingSafeEqual(want, got))
      return { name, user: c.user };
  }
  return undefined;
}

export function requireBearer(opts: BearerOptions): RequestHandler {
  return (req: Request, res: Response, next: NextFunction) => {
    const challenge = (error?: string) => {
      const parts = error ? [`error="${error}"`] : [];
      parts.push(`resource_metadata="${opts.resourceMetadataUrl}"`);
      res.set("WWW-Authenticate", `Bearer ${parts.join(", ")}`);
      res
        .status(401)
        .json(
          error ? { error, error_description: "invalid or expired access token" } : { error: "unauthorized" },
        );
    };
    const header = req.header("authorization");
    if (!header) return challenge();
    const match = /^Bearer +(\S+)$/i.exec(header);
    if (!match) return challenge("invalid_token");
    const machine = machineClientFor(req, match[1] as string, opts.machineClients);
    if (machine) {
      req.auth = {
        token: match[1] as string,
        clientId: `machine:${machine.name}`,
        scopes: [],
        expiresAt: Math.floor(opts.now().getTime() / 1000) + 3600,
        resource: new URL(opts.resource),
        extra: { email: machine.user, machine: machine.name },
      };
      return next();
    }
    const info = verifyAccess(opts.db, match[1] as string, opts.now().getTime());
    if (!info || info.resource !== opts.resource) return challenge("invalid_token");
    req.auth = {
      token: match[1] as string,
      clientId: info.clientId,
      scopes: info.scope.split(" ").filter(Boolean),
      expiresAt: Math.floor(info.expiresAt / 1000),
      resource: new URL(info.resource),
      extra: { email: info.email },
    };
    next();
  };
}
