import { describe, expect } from "vitest";
import { call, signIn, test } from "./harness.js";

const CLIENTS = 25;

describe("many clients", () => {
  test("25 signed-in clients connect, list and call at once and each gets its own answers", async ({
    box,
  }) => {
    const server = await box.signInServer();
    const { access } = await signIn(server.url);
    const reference = await server.client(access);
    const tools = (await reference.listTools()).tools;
    const agents = (await call(reference, "agents")).structuredContent;

    const durations: number[] = [];
    await Promise.all(
      Array.from({ length: CLIENTS }, async (_, i) => {
        const began = Date.now();
        const client = await server.client(access);
        const [listed, ran, sessions, ...missing] = await Promise.all([
          client.listTools(),
          call(client, "agents"),
          call(client, "sessions"),
          ...[0, 1, 2].map((j) => call(client, "wait", { session: `ghost-${i}-${j}` })),
        ]);
        durations.push(Date.now() - began);
        expect(listed.tools).toEqual(tools);
        expect(ran?.structuredContent).toEqual(agents);
        expect(sessions?.structuredContent).toEqual({ sessions: [] });
        missing.forEach((res, j) => {
          expect(res.structuredContent?.error).toBe("not_found");
          expect(res.structuredContent?.message).toContain(`ghost-${i}-${j}`);
        });
      }),
    );
    expect(Math.max(...durations)).toBeLessThan(10_000);
  });
});
