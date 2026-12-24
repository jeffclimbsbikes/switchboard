import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { parseConfig } from "../../src/config.js";
import { AccountsService } from "../../src/core/accounts.js";
import { SwitchboardError } from "../../src/core/api.js";
import { openDb } from "../../src/db.js";
import { createHttpApp } from "../../src/http/server.js";
import { createMcpServer } from "../../src/mcp/server.js";
import { FederatedAccounts } from "../../src/peer/accounts.js";
import { checkPeers } from "../../src/peer/check.js";
import {
  dropPki,
  FAKE_LOGIN,
  type FrontDoor,
  HAS_OPENSSL,
  makePki,
  type Peer,
  type Pki,
  startFrontDoor,
  startPeer,
  until,
} from "./harness.js";

const GUEST = "guest@example.com";
const OTHER = "other@example.com";

let pki: Pki;
const peers: Peer[] = [];
const fronts: FrontDoor[] = [];

beforeAll(() => {
  if (HAS_OPENSSL) pki = makePki();
});
afterAll(() => {
  if (pki) dropPki(pki);
});
afterEach(async () => {
  vi.restoreAllMocks();
  for (const f of fronts.splice(0)) await f.close();
  for (const p of peers.splice(0)) await p.close();
});

async function setup(extra: Record<string, unknown> = {}, peerOpts: Parameters<typeof startPeer>[1] = {}) {
  const peer = await startPeer(pki, peerOpts);
  peers.push(peer);
  const front = await startFrontDoor(pki, [{ id: "lab-box", url: peer.url }], extra);
  fronts.push(front);
  return { peer, front, fed: front.federation };
}

async function codeOf(p: Promise<unknown>): Promise<string> {
  const err = await p.then(
    () => undefined,
    (e: unknown) => e,
  );
  expect(err).toBeInstanceOf(SwitchboardError);
  return (err as SwitchboardError).code;
}

describe.skipIf(!HAS_OPENSSL)("federation over mutual TLS", () => {
  it("lists the peer's agents and workspaces as its own, marked with the peer as host", async () => {
    const { fed } = await setup();
    const agents = fed.agents();
    expect(agents.map((a) => a.id)).toEqual(["local", "remote"]);
    expect(agents.find((a) => a.id === "remote")).toMatchObject({ host: "lab-box", default: false });
    expect(agents.find((a) => a.id === "local")?.default).toBe(true);
    expect(fed.workspaces().map((w) => [w.id, w.host, w.default])).toEqual([
      ["main", undefined, true],
      ["work", "lab-box", true],
      ["other", "lab-box", false],
    ]);
  });

  it("runs start, wait, send, respond, refresh and stop on a peer agent, with continuous cursors", async () => {
    const { fed, peer, front } = await setup();
    const view = await fed.start({ prompt: "count", agent: "remote" });
    expect(peer.manager.list().map((s) => s.session)).toEqual([view.session]);
    expect(front.local.list()).toEqual([]);

    const first = await fed.wait(view.session, { maxWaitMs: 2000 });
    expect(first).toMatchObject({ session: view.session, state: "idle", reply: "turn 1" });

    const sent = await fed.send(view.session, "count");
    expect(sent.delivery).toBe("sent");
    const second = await fed.wait(view.session, { cursor: first.cursor, maxWaitMs: 2000 });
    expect(second.reply).toBe("turn 2");
    expect(second.cursor).toBeGreaterThan(first.cursor);
    const third = await fed.wait(view.session, { cursor: second.cursor, maxWaitMs: 100 });
    expect(third).toMatchObject({ state: "idle", cursor: second.cursor, activity: [] });

    expect((await fed.refresh(view.session)).state).toBe("idle");

    const asking = await fed.start({ prompt: "ask Which color? | red | blue", agent: "remote" });
    const pending = (await fed.wait(asking.session, { maxWaitMs: 2000 })).pending;
    expect(pending?.kind).toBe("question");
    await fed.respond(asking.session, pending?.id as string, "blue");
    expect((await fed.wait(asking.session, { maxWaitMs: 2000 })).reply).toBe("answered: blue");

    expect((await fed.stop(view.session, "close")).state).toBe("closed");
    expect(fed.list().find((s) => s.session === view.session)?.state).toBe("closed");
  });

  it("chooses the session name itself and retries when the peer already has it", async () => {
    vi.spyOn(Math, "random").mockReturnValue(0);
    const { fed, peer } = await setup();
    await peer.manager.start({ prompt: "count", name: "otter" });
    const view = await fed.start({ prompt: "count", agent: "remote" });
    expect(view.session).not.toBe("otter");
    expect(peer.manager.list().map((s) => s.session)).toContain(view.session);
    expect(await codeOf(peer.manager.start({ prompt: "count", name: "otter" }))).toBe("name_taken");
  });

  it("starts in the agent's host workspace and refuses one on another machine", async () => {
    const { fed, peer } = await setup();
    const view = await fed.start({ prompt: "count", agent: "remote", workspace: "other" });
    expect(view.workspace).toBe("other");
    expect(await codeOf(fed.start({ prompt: "count", agent: "remote", workspace: "main" }))).toBe(
      "bad_input",
    );
    expect(await codeOf(fed.start({ prompt: "count", agent: "local", workspace: "work" }))).toBe("bad_input");
    expect(await codeOf(fed.start({ prompt: "count", agent: "nope" }))).toBe("not_found");
    expect(peer.manager.list()).toHaveLength(1);
  });

  it("applies per-user rules on the front door", async () => {
    const users = {
      [GUEST]: { agents: ["remote"], workspaces: ["work"] },
      [OTHER]: { agents: ["local"] },
      "peerwide@example.com": { agents: ["lab-box"] },
    };
    const { fed, peer } = await setup({ users });
    expect(fed.agents({ email: OTHER }).map((a) => a.id)).toEqual(["local"]);
    expect(await codeOf(fed.start({ prompt: "count", agent: "remote" }, { email: OTHER }))).toBe("not_found");
    expect(fed.agents({ email: "peerwide@example.com" }).map((a) => a.id)).toEqual(["remote"]);
    expect(fed.workspaces({ email: GUEST }).map((w) => w.id)).toEqual(["work"]);
    expect(
      await codeOf(fed.start({ prompt: "count", agent: "remote", workspace: "other" }, { email: GUEST })),
    ).toBe("not_found");

    const mine = await fed.start({ prompt: "count", agent: "remote" }, { email: GUEST });
    expect(peer.manager.dashboardSessions()[0]?.owner).toBe(GUEST);
    expect(fed.list(undefined, { email: GUEST }).map((s) => s.session)).toEqual([mine.session]);
    expect(fed.list(undefined, { email: "peerwide@example.com" })).toEqual([]);
    expect(fed.list()).toHaveLength(1);
    expect(await codeOf(fed.send(mine.session, "count", { email: "peerwide@example.com" }))).toBe(
      "not_found",
    );
    expect(await codeOf(fed.wait(mine.session, {}, { email: "peerwide@example.com" }))).toBe("not_found");
    expect(
      await codeOf(Promise.resolve(fed.detail(mine.session, {}, { email: "peerwide@example.com" }))),
    ).toBe("not_found");
    const snap = fed.snapshot({ email: "peerwide@example.com" });
    expect(snap.sessions).toEqual([]);
    expect(snap.counts.total).toBe(0);
    expect(fed.snapshot().sessions[0]?.owner).toBe(GUEST);
    expect(fed.snapshot({ email: GUEST }).sessions[0]?.owner).toBeUndefined();
  });

  it("treats an entry that is both a peer id and a workspace id as only that workspace", async () => {
    const users = {
      [GUEST]: { agents: ["remote"], workspaces: ["lab-box"] },
      "explicit@example.com": { agents: ["peer:lab-box"], workspaces: ["peer:lab-box"] },
      "legacy@example.com": { agents: ["lab-box"], workspaces: ["main"] },
    };
    const { fed, peer } = await setup({ users }, { extraWorkspaces: ["lab-box"] });
    expect(fed.workspaces({ email: GUEST }).map((w) => w.id)).toEqual(["lab-box"]);
    expect(
      await codeOf(fed.start({ prompt: "count", agent: "remote", workspace: "work" }, { email: GUEST })),
    ).toBe("not_found");
    const view = await fed.start(
      { prompt: "count", agent: "remote", workspace: "lab-box" },
      { email: GUEST },
    );
    expect(view.workspace).toBe("lab-box");
    expect(peer.manager.list()).toHaveLength(1);

    expect(fed.workspaces({ email: "explicit@example.com" }).map((w) => w.id)).toEqual([
      "work",
      "other",
      "lab-box",
    ]);
    expect(fed.agents({ email: "explicit@example.com" }).map((a) => a.id)).toEqual(["remote"]);
    expect(fed.workspaces({ email: "legacy@example.com" }).map((w) => w.id)).toEqual(["main"]);
    expect(fed.agents({ email: "legacy@example.com" }).map((a) => a.id)).toEqual(["remote"]);

    const warnings = fed.problems();
    expect(warnings).toContain(
      'users."guest@example.com".workspaces: "lab-box" is both a peer id and a workspace id; it grants only the workspace. Use "peer:lab-box" to grant everything on the peer',
    );
    expect(warnings).toContain(
      'users."legacy@example.com".agents: bare peer id "lab-box" is deprecated; use "peer:lab-box"',
    );
    expect(warnings.filter((w) => w.includes("explicit@example.com"))).toEqual([]);
  });

  it("rejects a peer: grant that names no configured peer", () => {
    expect(() =>
      parseConfig({
        agents: { a: { driver: "fake" } },
        workspaces: { w: "/tmp" },
        users: { "x@example.com": { agents: ["peer:ghost"] } },
      }),
    ).toThrow(/peer:ghost/);
  });

  it("reads a peer session's detail through the dashboard contract", async () => {
    const { fed } = await setup();
    const view = await fed.start({ prompt: "count", agent: "remote" });
    await fed.wait(view.session, { maxWaitMs: 2000 });
    const detail = await fed.detail(view.session);
    expect(detail.session).toMatchObject({ name: view.session, agent: "remote", state: "idle" });
    expect(detail.events.length).toBeGreaterThan(0);
    const next = await fed.detail(view.session, { since: detail.lastSeq });
    expect(next.events).toEqual([]);
  });

  it("shows a name known on both sides as <name>@<peer> and always accepts that form", async () => {
    const { fed, peer, front } = await setup();
    await front.local.start({ prompt: "count", name: "otter" });
    await peer.manager.start({ prompt: "count", agent: "remote", name: "otter" });
    await fed.refreshPeers();
    const names = fed.list().map((s) => s.session);
    expect(names.sort()).toEqual(["otter", "otter@lab-box"]);
    const w = await fed.wait("otter@lab-box", { maxWaitMs: 2000 });
    expect(w.session).toBe("otter@lab-box");
    expect(w.reply).toBeDefined();
    expect(front.local.list().find((s) => s.session === "otter")).toBeDefined();
  });

  it("saves inline attachments in the peer's workspace inbox", async () => {
    const { fed, peer } = await setup();
    await fed.start({
      prompt: "count",
      agent: "remote",
      attachments: [{ name: "note.txt", data: Buffer.from("hello peer").toString("base64") }],
    });
    const files = readdirSync(join(peer.workspace, "inbox"));
    expect(files).toHaveLength(1);
    expect(readFileSync(join(peer.workspace, "inbox", files[0] as string), "utf8")).toBe("hello peer");
  });

  it("keeps its view fresh from the event stream and notifies from the owner's chat", async () => {
    const { fed, peer, front } = await setup({ users: { [GUEST]: { notify_chat: "chat-42" } } });
    const view = await fed.start({ prompt: "ask Proceed? | yes | no", agent: "remote" }, { email: GUEST });
    await until(() => front.notes.some((n) => n.kind === "waiting"));
    expect(front.notes[0]).toMatchObject({ session: view.session, kind: "waiting", chat: "chat-42" });
    expect(front.notes[0]?.text).toContain("Proceed?");
    await until(() => fed.list().find((s) => s.session === view.session)?.pending?.kind === "question");
    expect(fed.list()[0]?.state).toBe("waiting");

    const pending = fed.list()[0]?.pending?.id as string;
    await fed.respond(view.session, pending, "yes");
    await until(() => front.notes.some((n) => n.kind === "done"));
    expect(front.notes.find((n) => n.kind === "done")).toMatchObject({
      session: view.session,
      chat: "chat-42",
    });
    expect(peer.notes.length).toBeGreaterThan(0);
  });

  it("learns about sessions started on the peer by someone else", async () => {
    const { fed, peer } = await setup();
    await peer.manager.start({ prompt: "count", agent: "remote" });
    await until(() => fed.list().length === 1);
    expect(fed.list()[0]).toMatchObject({ agent: "remote", state: "idle" });
  });

  it("merges history across machines by time and names peers that do not answer", async () => {
    const { fed, peer, front } = await setup();
    const a = await front.local.start({ prompt: "count" });
    await new Promise((r) => setTimeout(r, 15));
    const b = await fed.start({ prompt: "count", agent: "remote" });
    const found = await (fed.history as NonNullable<typeof fed.history>)({});
    expect(found.entries.map((e) => e.session)).toEqual([b.session, a.session]);
    expect(found.unreachable).toBeUndefined();
    await peer.close();
    peers.splice(peers.indexOf(peer), 1);
    await fed.refreshPeers();
    const partial = await (fed.history as NonNullable<typeof fed.history>)({});
    expect(partial.entries.map((e) => e.session)).toEqual([a.session]);
    expect(partial.unreachable).toEqual(["lab-box"]);
  });

  it("lists a peer that is down as unreachable and fails calls that need it", async () => {
    const { fed, peer, front } = await setup();
    const view = await fed.start({ prompt: "count", agent: "remote" });
    await fed.wait(view.session, { maxWaitMs: 2000 });
    await peer.close();
    peers.splice(peers.indexOf(peer), 1);
    await fed.refreshPeers();

    expect(fed.agents().find((a) => a.id === "remote")?.unreachable).toBe(true);
    expect(fed.agents().find((a) => a.id === "local")?.unreachable).toBeUndefined();
    expect(fed.workspaces().find((w) => w.id === "work")?.unreachable).toBe(true);
    expect(fed.list().find((s) => s.session === view.session)).toMatchObject({
      state: "idle",
      unreachable: true,
    });
    expect(fed.snapshot().agents.find((a) => a.id === "remote")?.unreachable).toBe(true);

    expect(await codeOf(fed.start({ prompt: "count", agent: "remote" }))).toBe("unreachable");
    expect(await codeOf(fed.send(view.session, "count"))).toBe("unreachable");
    expect(await codeOf(fed.wait(view.session, {}))).toBe("unreachable");
    const err = await fed.stop(view.session, "close").catch((e: SwitchboardError) => e);
    expect((err as SwitchboardError).message).toMatch(/lab-box is not answering/);
    expect((await front.local.start({ prompt: "count" })).state).toBeDefined();

    const report = await checkPeers(front.config);
    expect(report.ok).toBe(false);
    expect(report.lines.join("\n")).toMatch(/peer lab-box: ✗ unreachable/);
  });

  it("still lists a down peer after a restart of the front door, from its saved view", async () => {
    const peer = await startPeer(pki);
    peers.push(peer);
    const cache = mkdtempSync(join(tmpdir(), "sb-peer-cache-"));
    try {
      const first = await startFrontDoor(pki, [{ id: "lab-box", url: peer.url }], {}, cache);
      await first.close();
      await peer.close();
      peers.splice(0);
      const second = await startFrontDoor(pki, [{ id: "lab-box", url: peer.url }], {}, cache);
      fronts.push(second);
      expect(second.federation.agents().find((a) => a.id === "remote")?.unreachable).toBe(true);
      expect(second.federation.workspaces().some((w) => w.id === "work" && w.unreachable)).toBe(true);
    } finally {
      rmSync(cache, { recursive: true, force: true });
    }
  });

  it("drops a peer agent whose id is already served locally and reports it", async () => {
    const { fed } = await setup({
      agents: { local: { driver: "fake", default: true }, remote: { driver: "fake" } },
    });
    expect(fed.agents().filter((a) => a.id === "remote")).toHaveLength(1);
    expect(fed.agents().find((a) => a.id === "remote")?.host).toBeUndefined();
    expect(fed.problems().join("\n")).toMatch(/agent "remote" of lab-box is dropped/);
    const report = await checkPeers(fronts[0]?.config as never);
    expect(report.lines.join("\n")).toMatch(/dropped.*agent remote/);
  });

  it("namespaces peer login accounts and drives login through the peer", async () => {
    const { fed, front } = await setup(
      {},
      { agents: { remote: { driver: "claude", executable: FAKE_LOGIN, default: true } } },
    );
    const accounts = new FederatedAccounts(new AccountsService({ config: front.config }), fed);
    expect(accounts.accounts().map((a) => [a.id, a.peer, a.agents])).toEqual([
      ["lab-box:self", "lab-box", ["remote"]],
    ]);
    const account = accounts.accounts()[0] as ReturnType<typeof accounts.accounts>[number];
    expect(await accounts.status(account)).toMatchObject({ account: "lab-box:self", status: "logged_out" });
    const { loginId, url } = await accounts.startLogin(account);
    expect(url).toMatch(/^https:\/\/claude\.com\//);
    const outcome = await accounts.submitCode(account, loginId, "good-code#abc");
    expect(outcome.ok).toBe(true);
    expect(await accounts.status(account)).toMatchObject({ account: "lab-box:self", status: "logged_in" });
    accounts.close();
  });

  it("merges the peer's usage into the snapshot and hint", async () => {
    const { fed } = await setup();
    const view = await fed.start({ prompt: "count", agent: "remote" });
    await fed.wait(view.session, { maxWaitMs: 2000 });
    await fed.refreshPeers();
    const snap = fed.snapshot();
    expect(snap.usage.agents.map((a) => a.agent)).toContain("remote");
    expect(snap.counts.total).toBe(1);
    expect(snap.agents.find((a) => a.id === "remote")).toMatchObject({ host: "lab-box", live: 1 });
  });

  it("refreshes every idle session the caller can see, on both machines", async () => {
    const { fed, front } = await setup();
    const a = await front.local.start({ prompt: "count" });
    const b = await fed.start({ prompt: "count", agent: "remote" });
    await fed.wait(a.session, { maxWaitMs: 2000 });
    await fed.wait(b.session, { maxWaitMs: 2000 });
    const report = await fed.refreshAll();
    expect(report.refreshed.map((s) => s.session).sort()).toEqual([a.session, b.session].sort());
  });

  it("serves the merged view and peer session detail through the dashboard routes", async () => {
    const { fed, front, peer } = await setup(
      {},
      { agents: { remote: { driver: "claude", executable: FAKE_LOGIN, default: true } } },
    );
    const view = await fed.start({ prompt: "count", agent: "remote" });
    await fed.wait(view.session, { maxWaitMs: 2000 });
    const app = createHttpApp({
      config: front.config,
      db: openDb(":memory:"),
      createMcpServer: () => createMcpServer(fed, { maxWaitMs: 500 }),
      dashboard: fed,
      accounts: new FederatedAccounts(new AccountsService({ config: front.config }), fed),
    });
    const listener = app.listen(0, "127.0.0.1");
    await new Promise((r) => listener.once("listening", r));
    const base = `http://127.0.0.1:${(listener.address() as AddressInfo).port}`;
    try {
      const state = (await (await fetch(`${base}/dashboard/api/state?tools=0`)).json()) as {
        agents: { id: string; host?: string }[];
        sessions: { name: string }[];
      };
      expect(state.agents.map((a) => [a.id, a.host])).toEqual([
        ["local", undefined],
        ["remote", "lab-box"],
      ]);
      expect(state.sessions.map((s) => s.name)).toEqual([view.session]);
      const detail = await fetch(`${base}/dashboard/api/sessions/${view.session}`);
      expect(detail.status).toBe(200);
      expect(((await detail.json()) as { session: { name: string } }).session.name).toBe(view.session);
      const accounts = (await (await fetch(`${base}/dashboard/api/accounts`)).json()) as {
        account: string;
      }[];
      expect(accounts.map((a) => a.account)).toEqual(["lab-box:self"]);

      await peer.close();
      peers.splice(peers.indexOf(peer), 1);
      await fed.refreshPeers();
      expect((await fetch(`${base}/dashboard/api/sessions/${view.session}`)).status).toBe(503);
      const down = (await (await fetch(`${base}/dashboard/api/state?tools=0`)).json()) as {
        agents: { id: string; unreachable?: boolean }[];
        sessions: { unreachable?: boolean }[];
      };
      expect(down.agents.find((a) => a.id === "remote")?.unreachable).toBe(true);
      expect(down.sessions[0]?.unreachable).toBe(true);
    } finally {
      await new Promise((r) => listener.close(r));
    }
  });

  it("shows unreachable machines in the MCP tool output", async () => {
    const { fed, peer } = await setup();
    const view = await fed.start({ prompt: "count", agent: "remote" });
    await peer.close();
    peers.splice(peers.indexOf(peer), 1);
    await fed.refreshPeers();
    const server = createMcpServer(fed, { maxWaitMs: 500 });
    const client = new Client({ name: "t", version: "0" });
    const [a, b] = InMemoryTransport.createLinkedPair();
    await Promise.all([server.connect(a), client.connect(b)]);
    const text = async (name: string, args: Record<string, unknown> = {}) =>
      ((await client.callTool({ name, arguments: args })) as { content: { text: string }[] }).content[0]
        ?.text ?? "";
    expect(await text("agents")).toContain("NOT ANSWERING");
    expect(await text("sessions")).toContain("not answering");
    const failed = (await client.callTool({
      name: "send",
      arguments: { session: view.session, message: "hi" },
    })) as unknown as {
      isError?: boolean;
      structuredContent: { error: string; message: string };
    };
    expect(failed.isError).toBe(true);
    expect(failed.structuredContent).toMatchObject({ error: "unreachable" });
    expect(failed.structuredContent.message).toMatch(/lab-box is not answering/);
    await client.close();
    await server.close();
  });
});
