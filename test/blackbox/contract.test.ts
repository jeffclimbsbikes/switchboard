import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect } from "vitest";
import { call, test } from "./harness.js";

const FILE = join(import.meta.dirname, "../../crates/blackbox/contract.json");
const UPDATE = process.env.UPDATE_CONTRACT === "1";

describe("contract", () => {
  test("tools, schemas, instructions and fresh-server answers match contract.json", async ({ box }) => {
    const server = await box.server({
      max_wait: "25s",
      archive: { summarizer: { agent: "claude" } },
      agents: {
        claude: {
          driver: "claude",
          description: "Careful work.",
          default: true,
          models: [
            { id: "large", label: "Large", input_price: 3, output_price: 15, default: true },
            { id: "small", description: "Cheap." },
          ],
        },
        other: { driver: "acp", command: ["switchboard-no-such-agent"], workspace: "second" },
      },
      workspaces: {
        first: { path: box.dir("first"), description: "Main project", default: true },
        second: box.dir("second"),
      },
    });
    const plain = await box.server({ state_dir: box.dir("plain-state") });
    const client = await server.client();
    const answer = async (name: string, args: Record<string, unknown> = {}) => {
      const res = await call(client, name, args);
      return { isError: res.isError === true, data: res.structuredContent };
    };
    const { tools } = await client.listTools();
    const actual = JSON.parse(
      JSON.stringify({
        server: client.getServerVersion()?.name,
        instructions: client.getInstructions(),
        tools: [...tools].sort((a, b) => a.name.localeCompare(b.name)),
        fresh: {
          agents: await answer("agents"),
          sessions: await answer("sessions"),
          history: await answer("history"),
        },
        toolsWithoutArchiveOrPeers: (await (await plain.client()).listTools()).tools
          .map((t) => t.name)
          .sort(),
        errors: {
          wait: await answer("wait", { session: "nobody" }),
          send: await answer("send", { session: "nobody", message: "hi" }),
          respond: await answer("respond", { session: "nobody", request: "r", answer: "allow" }),
          stop: await answer("stop", { session: "nobody" }),
          refresh: await answer("refresh", { session: "nobody" }),
          history: await answer("history", { session: "nobody" }),
          startUnknownAgent: await answer("start", { prompt: "hi", agent: "nobody" }),
          startUnknownWorkspace: await answer("start", { prompt: "hi", workspace: "nowhere" }),
        },
      }).replaceAll(box.root, "<root>"),
    );
    if (UPDATE) writeFileSync(FILE, `${JSON.stringify(actual, null, 2)}\n`);
    expect(actual).toEqual(JSON.parse(readFileSync(FILE, "utf8")));
  });
});
