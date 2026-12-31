import { closeSync, mkdtempSync, openSync, rmSync, statfsSync, writeSync } from "node:fs";
import { join } from "node:path";
import { describe, expect } from "vitest";
import { call, freePort, mcpStatus, register, signIn, test } from "./harness.js";

const DISK = process.env.BLACKBOX_SMALL_DISK;

function fill(path: string) {
  const fd = openSync(path, "w");
  let size = 64 * 1024;
  while (size > 0) {
    try {
      writeSync(fd, Buffer.alloc(size, 1));
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code !== "ENOSPC") throw err;
      size >>= 1;
    }
  }
  closeSync(fd);
}

describe.skipIf(!DISK)("disk full", () => {
  test("writes fail with a clear error, nothing is lost, and it works again with space", async ({ box }) => {
    const disk = mkdtempSync(join(DISK as string, "sb-"));
    try {
      expect(statfsSync(disk).blocks * statfsSync(disk).bsize).toBeLessThan(64 * 1024 * 1024);
      const server = await box.signInServer({ state_dir: join(disk, "state") });
      const before = await signIn(server.url);

      fill(join(disk, "filler"));
      let failure = "";
      for (let i = 0; i < 1_000 && !failure; i++) {
        await register(server.url).catch((err: Error) => {
          failure = err.message;
        });
      }
      expect(failure).toMatch(/^register: 5\d\d \{"error":"server_error"/);
      expect(server.proc.output).toMatch(/disk is full/);
      expect(server.proc.result).toBeUndefined();
      expect(await mcpStatus(server.url, before.access)).toBe(200);
      const client = await server.client(before.access);
      expect((await call(client, "sessions")).structuredContent).toEqual({ sessions: [] });

      rmSync(join(disk, "filler"));
      const after = await signIn(server.url);
      await server.restart("SIGKILL");
      expect(await mcpStatus(server.url, before.access)).toBe(200);
      expect(await mcpStatus(server.url, after.access)).toBe(200);
    } finally {
      rmSync(disk, { recursive: true, force: true });
    }
  });

  test("a first start on a full disk exits saying why, and succeeds once there is space", async ({ box }) => {
    const disk = mkdtempSync(join(DISK as string, "sb-"));
    try {
      const state_dir = join(disk, "state");
      const config = box.writeConfig(box.settings(await freePort(), { state_dir }));
      fill(join(disk, "filler"));
      const res = await box.cli(["serve", "--config", config]);
      expect(res.code).toBe(1);
      expect(res.stderr).toMatch(/disk is full|ENOSPC|disk I\/O error/);

      rmSync(join(disk, "filler"));
      const server = await box.signInServer({ state_dir });
      await signIn(server.url);
    } finally {
      rmSync(disk, { recursive: true, force: true });
    }
  });
});
