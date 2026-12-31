import { request } from "node:http";
import { join } from "node:path";
import type { Box } from "./harness.js";
import { until } from "./harness.js";

export const socketOf = (box: Box) => join(box.state, "control.sock");

export function ask(socketPath: string, path: string, method = "GET") {
  return new Promise<{ status: number; body: Record<string, unknown> }>((done, fail) => {
    const req = request({ socketPath, path, method, agent: false }, (res) => {
      let text = "";
      res.setEncoding("utf8");
      res.on("data", (d) => {
        text += d;
      });
      res.on("end", () => done({ status: res.statusCode ?? 0, body: JSON.parse(text) }));
    });
    req.on("error", fail);
    req.end();
  });
}

export interface Session {
  name: string;
  title: string;
  agent: string;
  state: string;
  since: string;
  question?: string;
}

export interface Status {
  service: boolean;
  state: string;
  dashboardUrl: string | null;
  counts: { working: number; needsYou: number; idle: number };
  sessions: Session[];
  machines: { name: string; reachable: boolean; reason?: string }[];
  upstream?: { name: string; owner?: string; connected: boolean };
  request?: { id: string; name: string; account: string; from: string };
}

export const status = async (socket: string) => (await ask(socket, "/v1/status")).body as unknown as Status;

/** Waits for the socket, which opens just after the listeners. */
export const listening = (socket: string) =>
  until("the control socket to answer", () => ask(socket, "/v1/status").catch(() => undefined));

export function events(socketPath: string) {
  const seen: Status[] = [];
  const at: number[] = [];
  let ended = false;
  let type = "";
  const req = request({ socketPath, path: "/v1/events", agent: false }, (res) => {
    type = res.headers["content-type"] ?? "";
    let buffer = "";
    res.setEncoding("utf8");
    res.on("data", (d) => {
      buffer += d;
      const blocks = buffer.split("\n\n");
      buffer = blocks.pop() ?? "";
      for (const block of blocks) {
        const data = /^event: status\ndata: (.*)$/.exec(block)?.[1];
        if (!data) continue;
        seen.push(JSON.parse(data));
        at.push(Date.now());
      }
    });
    res.on("end", () => {
      ended = true;
    });
  });
  req.on("error", () => {
    ended = true;
  });
  req.end();
  return {
    seen,
    at,
    type: () => type,
    ended: () => ended,
    next: (what: string, match: (s: Status) => boolean, ms?: number) =>
      until(what, () => seen.find(match), ms),
    close: () => req.destroy(),
  };
}
