import { request } from "node:http";
import type { Status } from "./status.js";

const TIMEOUT_MS = 10_000;

/** The running engine's status, or `undefined` when none is listening on the socket. */
export function fetchStatus(socket: string): Promise<Status | undefined> {
  return new Promise((resolve, reject) => {
    const req = request({ socketPath: socket, path: "/v1/status", timeout: TIMEOUT_MS }, (res) => {
      let body = "";
      res.setEncoding("utf8");
      res.on("data", (chunk) => {
        body += chunk;
      });
      res.on("error", reject);
      res.on("end", () => {
        if (res.statusCode !== 200)
          return reject(new Error(`the engine answered ${res.statusCode}: ${body}`));
        try {
          resolve(JSON.parse(body) as Status);
        } catch (err) {
          reject(err);
        }
      });
    });
    req.on("timeout", () => req.destroy(new Error("the engine did not answer")));
    req.on("error", (err: NodeJS.ErrnoException) => {
      if (err.code === "ENOENT" || err.code === "ECONNREFUSED" || err.code === "ENOTSOCK") resolve(undefined);
      else reject(err);
    });
    req.end();
  });
}
