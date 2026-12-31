import { mkdirSync, rmSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { dirname } from "node:path";
import type { Checks } from "./checks.js";
import type { Status } from "./status.js";

const COALESCE_MS = 250;
/** For what changes without an event, such as a peer's reachability or a session being archived. */
const RECHECK_MS = 5_000;
const KEEPALIVE_MS = 15_000;
const CLOSE_GRACE_MS = 2_000;
/** `sun_path` holds 104 bytes on macOS with the final NUL, and longer paths get cut short without a word. */
const SOCKET_PATH_MAX = 103;

export interface ControlOptions {
  socket: string;
  status: () => Status;
  checks: () => Promise<Checks>;
  restart: () => void;
  /** Calls `changed` whenever the status may differ; returns the unsubscribe. */
  watch: (changed: () => void) => () => void;
}

export interface Control {
  /** Sends the status now, for a change that cannot wait or has no event. */
  publish(): void;
  close(): Promise<void>;
}

/** The local control socket described in docs/control-socket.md. */
export async function openControl(options: ControlOptions): Promise<Control> {
  const { socket } = options;
  if (Buffer.byteLength(socket) > SOCKET_PATH_MAX) {
    throw new Error(`${socket} is longer than a socket path may be (${SOCKET_PATH_MAX} bytes)`);
  }
  mkdirSync(dirname(socket), { recursive: true });
  rmSync(socket, { force: true });

  const streams = new Map<ServerResponse, string>();
  let pending: NodeJS.Timeout | undefined;
  let recheck: NodeJS.Timeout | undefined;
  let keepalive: NodeJS.Timeout | undefined;
  let published = 0;

  const send = (res: ServerResponse, body: string) => {
    if (body === streams.get(res) || res.writableNeedDrain) return;
    res.write(`event: status\ndata: ${body}\n\n`);
    streams.set(res, body);
  };

  const publish = () => {
    clearTimeout(pending);
    pending = undefined;
    if (streams.size === 0) return;
    published = Date.now();
    const body = JSON.stringify(options.status());
    for (const res of streams.keys()) send(res, body);
  };

  const schedule = () => {
    if (pending || streams.size === 0) return;
    pending = setTimeout(publish, Math.max(0, published + COALESCE_MS - Date.now()));
  };

  const unwatch = options.watch(schedule);

  const unsubscribe = (res: ServerResponse) => {
    streams.delete(res);
    if (streams.size > 0) return;
    clearTimeout(pending);
    clearInterval(recheck);
    clearInterval(keepalive);
    pending = undefined;
    recheck = undefined;
  };

  const subscribe = (res: ServerResponse) => {
    res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-store" });
    streams.set(res, "");
    res.on("close", () => unsubscribe(res));
    send(res, JSON.stringify(options.status()));
    if (recheck) return;
    recheck = setInterval(schedule, RECHECK_MS);
    keepalive = setInterval(() => {
      for (const stream of streams.keys()) stream.write(": keepalive\n\n");
    }, KEEPALIVE_MS);
  };

  const json = (res: ServerResponse, code: number, body: unknown) => {
    res.writeHead(code, { "content-type": "application/json" });
    res.end(JSON.stringify(body));
  };

  const route = async (req: IncomingMessage, res: ServerResponse) => {
    switch (`${req.method} ${req.url?.split("?")[0]}`) {
      case "GET /v1/status":
        return json(res, 200, options.status());
      case "GET /v1/events":
        return subscribe(res);
      case "GET /v1/checks":
        return json(res, 200, await options.checks());
      case "POST /v1/restart":
        json(res, 202, { state: "finishing" });
        return options.restart();
      default:
        return json(res, 404, { error: "not_found", message: `There is no ${req.method} ${req.url} here.` });
    }
  };

  const server = createServer((req, res) => {
    route(req, res).catch((err) => {
      if (res.headersSent) return void res.destroy();
      json(res, 500, { error: "internal", message: err instanceof Error ? err.message : String(err) });
    });
  });

  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    // The socket is bound inside listen(), so the umask makes it 0600 from the first moment.
    const umask = process.umask(0o177);
    try {
      server.listen(socket, resolve);
    } finally {
      process.umask(umask);
    }
  });
  const remove = () => rmSync(socket, { force: true });
  process.on("exit", remove);

  return {
    publish,
    async close() {
      unwatch();
      publish();
      for (const res of streams.keys()) res.end();
      await new Promise<void>((resolve) => {
        const timer = setTimeout(() => server.closeAllConnections(), CLOSE_GRACE_MS);
        server.close(() => {
          clearTimeout(timer);
          resolve();
        });
      });
      remove();
      process.off("exit", remove);
    },
  };
}
