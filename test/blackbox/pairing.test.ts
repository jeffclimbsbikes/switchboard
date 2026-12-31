import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { request } from "node:https";
import { connect } from "node:net";
import { join } from "node:path";
import { describe, expect } from "vitest";
import { type Box, call, type Server, test, until } from "./harness.js";
import { add, frontSettings, openCode, pair, startMachine } from "./pairing.js";

interface Agent {
  id: string;
  unreachable?: boolean;
}

async function agents(main: Server) {
  const client = await main.client();
  const res = await call(client, "agents");
  const listed = res.structuredContent?.agents as Agent[];
  return Object.fromEntries(listed.map((a) => [a.id, !a.unreachable]));
}

const paired = async (box: Box, ...names: string[]) => {
  const machines = [];
  for (const name of names) machines.push(await startMachine(box, name));
  const main = await box.server(await frontSettings());
  for (const machine of machines) await pair(box, main, machine);
  await until("every machine to answer", async () => Object.values(await agents(main)).every(Boolean));
  return { main, machines };
};

const hello = (port: number, identity?: { cert: Buffer; key: Buffer }) =>
  new Promise<number>((done, fail) => {
    const req = request(
      {
        host: "127.0.0.1",
        port,
        path: "/link/v1/hello",
        agent: false,
        rejectUnauthorized: false,
        ...identity,
      },
      (res) => {
        res.resume();
        done(res.statusCode ?? 0);
      },
    );
    req.on("error", fail);
    req.end();
  });

function stranger(box: Box) {
  const dir = box.dir("stranger");
  const [cert, key] = [join(dir, "cert.pem"), join(dir, "key.pem")];
  execFileSync(
    "openssl",
    [
      ...["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"],
      ...["-days", "1", "-subj", "/CN=stranger", "-keyout", key, "-out", cert],
    ],
    { stdio: "pipe" },
  );
  return { cert: readFileSync(cert), key: readFileSync(key) };
}

const ALL = { claude: true, "a/claude": true, "b/claude": true };

describe.concurrent("pairing", () => {
  test("the main one lists its own and both machines' agents and workspaces", async ({ box }) => {
    const { main } = await paired(box, "a", "b");
    expect(await agents(main)).toEqual(ALL);
    const res = await call(await main.client(), "agents");
    const workspaces = res.structuredContent?.workspaces as { id: string }[];
    expect(workspaces.map((w) => w.id).sort()).toEqual(["a/ws", "b/ws", "ws"]);
    const listed = await box.cli(["machines", "--json", "--config", main.config]);
    expect(JSON.parse(listed.stdout)).toMatchObject([
      { name: "a", reachable: true },
      { name: "b", reachable: true },
    ]);
  });

  test("a wrong code pairs nothing", async ({ box }) => {
    const machine = await startMachine(box, "a");
    const main = await box.server(await frontSettings());
    const code = await openCode(box, machine);
    const wrong = code.slice(0, -1) + (code.endsWith("7") ? "8" : "7");
    expect((await add(box, main, machine, wrong).exited()).code).not.toBe(0);
    expect(await agents(main)).toEqual({ claude: true });
  });

  test("a paired machine answers no one else", async ({ box }) => {
    const { machines } = await paired(box, "a");
    const port = machines[0]?.port as number;
    // Turned away in the handshake or by the answer: either is no.
    const refused = (status: Promise<number>) => status.then((s) => s !== 200).catch(() => true);
    expect(await refused(hello(port, stranger(box)))).toBe(true);
    expect(await refused(hello(port))).toBe(true);
  });

  test("a killed machine shows as unreachable, the main one stays quick, and it comes back", async ({
    box,
  }) => {
    const { main, machines } = await paired(box, "a", "b");
    await machines[0]?.server.kill9();
    await until("a to show as unreachable", async () => (await agents(main))["a/claude"] === false);

    const client = await main.client();
    const began = Date.now();
    expect(await agents(main)).toEqual({ ...ALL, "a/claude": false });
    await call(client, "sessions");
    const refused = await call(client, "start", { prompt: "hi", agent: "a/claude" });
    expect(Date.now() - began).toBeLessThan(2_000);
    expect(refused.structuredContent?.error).toBe("unreachable");

    await machines[0]?.server.start();
    await until("a to come back", async () => (await agents(main))["a/claude"], 20_000);
    expect(await agents(main)).toEqual(ALL);
  });

  test("a main one restarted while a machine is down still lists it, as unreachable", async ({ box }) => {
    const { main, machines } = await paired(box, "a", "b");
    await machines[0]?.server.kill9();
    await main.restart("SIGKILL");
    expect(await agents(main)).toEqual({ ...ALL, "a/claude": false });
    await machines[0]?.server.start();
    await until("a to come back", async () => (await agents(main))["a/claude"], 20_000);
  });

  test("SIGTERM stops a main one with machines, and a machine with its main one attached", async ({
    box,
  }) => {
    const { main, machines } = await paired(box, "a");
    expect(await machines[0]?.server.stop()).toEqual({ code: 0, signal: null });
    expect(await main.stop()).toEqual({ code: 0, signal: null });
  });

  test("SIGTERM stops a machine while a connection to it is still in its TLS handshake", async ({ box }) => {
    const { machines } = await paired(box, "a");
    const machine = machines[0];
    if (!machine) throw new Error("no machine");
    const socket = connect(machine.port, "127.0.0.1");
    socket.on("error", () => {});
    await new Promise((resolve) => socket.once("connect", resolve));
    expect(await machine.server.stop()).toEqual({ code: 0, signal: null });
    socket.destroy();
  });
});
