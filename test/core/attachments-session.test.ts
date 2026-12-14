import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { afterAll, afterEach, describe, expect, it } from "vitest";
import { parseConfig } from "../../src/config.js";
import { SwitchboardError } from "../../src/core/api.js";
import { SessionManager } from "../../src/core/sessions.js";
import { openDb } from "../../src/db.js";
import type { AgentSession, Driver, DriverStartOptions } from "../../src/drivers/driver.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import { createMcpServer } from "../../src/mcp/server.js";
import { FAKE_SSH, fakeRemote } from "../fixtures/fake-remote.js";

const FAKE_SUDO = resolve(import.meta.dirname, "../fixtures/fake-sudo.sh");
const b64 = (text: string) => Buffer.from(text).toString("base64");
const NOW = new Date("2026-12-14T22:30:15Z");
const STAMP = "20261214-223015";

class Recording implements Driver {
  readonly kind = "fake" as const;
  readonly texts: string[] = [];
  private readonly inner = new FakeDriver();
  async start(options: DriverStartOptions): Promise<AgentSession> {
    const session = await this.inner.start(options);
    return {
      ...session,
      prompt: (text: string) => {
        this.texts.push(text);
        return session.prompt(text);
      },
      respond: (id, answer) => session.respond(id, answer),
      interrupt: () => session.interrupt(),
      close: () => session.close(),
    };
  }
}

const dirs: string[] = [];
const managers: SessionManager[] = [];
const temp = () => {
  const dir = mkdtempSync(join(tmpdir(), "attach-session-"));
  dirs.push(dir);
  return dir;
};
afterEach(async () => {
  for (const m of managers.splice(0)) await m.shutdown();
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});

function setup(raw: Record<string, unknown> = {}, attachments: Record<string, unknown> = {}) {
  const workspace = temp();
  const driver = new Recording();
  const config = parseConfig({
    agents: { fake: { driver: "fake" } },
    workspaces: { main: workspace },
    max_wait: 200,
    ...raw,
  });
  const manager = new SessionManager({
    config,
    db: openDb(":memory:"),
    drivers: { fake: driver },
    attachments: { now: () => NOW, ...attachments },
  });
  managers.push(manager);
  return { manager, driver, workspace };
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function until(check: () => boolean, ms = 3000) {
  const deadline = Date.now() + ms;
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out");
    await sleep(10);
  }
}

const NOTE = `\n\nAttached files (saved in inbox/ in your workspace):\n- inbox/${STAMP}-a.txt (text/plain, 5 B, uploaded)`;

describe("start with attachments", () => {
  it("writes inbox/ in the workspace and tells the agent where the files are", async () => {
    const { manager, driver, workspace } = setup();
    const { session } = await manager.start({
      prompt: "reply a",
      attachments: [{ data: b64("hello"), name: "a.txt", media_type: "text/plain" }],
    });
    expect(readFileSync(join(workspace, "inbox", `${STAMP}-a.txt`), "utf8")).toBe("hello");
    expect(driver.texts).toEqual([`reply a${NOTE}`]);
    expect(manager.list().find((s) => s.session === session)?.title).toBe("reply a");
  });

  it("starts without a note or an inbox when there are no attachments", async () => {
    const { manager, driver, workspace } = setup();
    await manager.start({ prompt: "reply a", attachments: [] });
    expect(driver.texts).toEqual(["reply a"]);
    expect(existsSync(join(workspace, "inbox"))).toBe(false);
  });

  it("creates no session when an attachment is rejected", async () => {
    const { manager, driver, workspace } = setup();
    for (const attachments of [
      [{ data: "###", name: "a.txt" }],
      [{ data: Buffer.alloc(8 * 1024 * 1024 + 1).toString("base64"), name: "big" }],
      [{ url: "http://127.0.0.1:1/x" }],
    ]) {
      const err = (await manager.start({ prompt: "reply a", attachments }).catch((e) => e)) as Error;
      expect(err).toBeInstanceOf(SwitchboardError);
      expect((err as SwitchboardError).code).toBe("bad_input");
      expect(err.message).toMatch(/^Attachment 1/);
    }
    expect(manager.list()).toEqual([]);
    expect(driver.texts).toEqual([]);
    expect(existsSync(join(workspace, "inbox"))).toBe(false);
  });

  it("does not save anything when the agent or workspace is invalid", async () => {
    const { manager, workspace } = setup();
    await expect(
      manager.start({ prompt: "x", agent: "nope", attachments: [{ data: b64("x"), name: "a" }] }),
    ).rejects.toThrow(/no agent/);
    expect(existsSync(join(workspace, "inbox"))).toBe(false);
  });
});

describe("send with attachments", () => {
  it("saves immediately and queues the note with the message while the session is busy", async () => {
    const { manager, driver, workspace } = setup();
    const { session } = await manager.start({ prompt: "slow 150" });
    const sent = await manager.send(session, "look at this", undefined, {
      attachments: [{ data: b64("hello"), name: "a.txt", media_type: "text/plain" }],
    });
    expect(sent.delivery).toBe("queued");
    expect(readFileSync(join(workspace, "inbox", `${STAMP}-a.txt`), "utf8")).toBe("hello");
    expect(manager.detail(session).queue.map((q) => q.text)).toEqual([`look at this${NOTE}`]);
    await until(() => driver.texts.length === 2);
    expect(driver.texts[1]).toBe(`look at this${NOTE}`);
  });

  it("sends the note right away to an idle session", async () => {
    const { manager, driver } = setup();
    const { session } = await manager.start({ prompt: "reply a" });
    await manager.wait(session, { maxWaitMs: 1000 });
    const sent = await manager.send(session, "reply b", undefined, {
      attachments: [{ data: b64("hello"), name: "a.txt", media_type: "text/plain" }],
    });
    expect(sent.delivery).toBe("sent");
    expect(driver.texts[1]).toBe(`reply b${NOTE}`);
  });

  it("sends nothing when an attachment fails", async () => {
    const { manager, driver } = setup();
    const { session } = await manager.start({ prompt: "reply a" });
    await manager.wait(session, { maxWaitMs: 1000 });
    const err = (await manager
      .send(session, "reply b", undefined, { attachments: [{ data: "###", name: "a.txt" }] })
      .catch((e) => e)) as SwitchboardError;
    expect(err.code).toBe("bad_input");
    expect(driver.texts).toEqual(["reply a"]);
    expect(manager.detail(session).queue).toEqual([]);
  });

  it("still requires a message", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "reply a" });
    await expect(
      manager.send(session, "  ", undefined, { attachments: [{ data: b64("x"), name: "a" }] }),
    ).rejects.toThrow(/no message/);
  });
});

describe("attachments for run_as and ssh agents", () => {
  const remote = fakeRemote();
  afterAll(() => remote.cleanup());

  it("writes as the agent's user through sudo", async () => {
    const work = temp();
    const log = join(temp(), "sudo.log");
    process.env.FAKE_SUDO_LOG = log;
    try {
      const { manager } = setup(
        { agents: { fake: { driver: "claude", run_as: "alice" } }, workspaces: { main: work } },
        { sudoPath: FAKE_SUDO },
      );
      await manager.start({ prompt: "reply a", attachments: [{ data: b64("hello"), name: "a.txt" }] });
      expect(readFileSync(join(work, "inbox", `${STAMP}-a.txt`), "utf8")).toBe("hello");
      expect(readFileSync(log, "utf8")).toContain("-n -u alice -H -- bash -c");
    } finally {
      delete process.env.FAKE_SUDO_LOG;
    }
  });

  it("writes on the agent's host over ssh, expanding ~", async () => {
    const { manager } = setup(
      {
        agents: { fake: { driver: "claude", host: "build-box" } },
        workspaces: { main: { path: "~/proj", host: "build-box" } },
      },
      { sshPath: FAKE_SSH },
    );
    const { session } = await manager.start({
      prompt: "reply a",
      attachments: [{ data: b64("remote"), name: "a.txt" }],
    });
    expect(readFileSync(join(remote.home, "proj/inbox", `${STAMP}-a.txt`), "utf8")).toBe("remote");
    await manager.wait(session, { maxWaitMs: 1000 });
    await manager.send(session, "again", undefined, { attachments: [{ data: b64("two"), name: "b.txt" }] });
    expect(readdirSync(join(remote.home, "proj/inbox")).sort()).toEqual([`${STAMP}-a.txt`, `${STAMP}-b.txt`]);
  });
});

describe("through MCP", () => {
  it("accepts attachments on start and send and lists them in the tool schemas", async () => {
    const { manager, workspace } = setup();
    const server = createMcpServer(manager, { maxWaitMs: 200 });
    const [a, b] = InMemoryTransport.createLinkedPair();
    const client = new Client({ name: "t", version: "0" });
    await Promise.all([server.connect(a), client.connect(b)]);
    const tools = (await client.listTools()).tools;
    for (const name of ["start", "send"]) {
      const props = tools.find((t) => t.name === name)?.inputSchema.properties as Record<string, unknown>;
      expect(props.attachments).toBeDefined();
    }
    const started = (await client.callTool({
      name: "start",
      arguments: { prompt: "reply a", attachments: [{ data: b64("hello"), name: "a.txt" }] },
    })) as unknown as { structuredContent: { session: string }; isError?: boolean };
    expect(started.isError).toBeFalsy();
    expect(readdirSync(join(workspace, "inbox"))).toEqual([`${STAMP}-a.txt`]);
    const bad = (await client.callTool({
      name: "send",
      arguments: {
        session: started.structuredContent.session,
        message: "more",
        attachments: [{ data: "###", name: "x" }],
      },
    })) as unknown as { isError?: boolean; content: { text: string }[] };
    expect(bad.isError).toBe(true);
    expect(bad.content[0]?.text).toMatch(/not valid base64/);
  });
});
